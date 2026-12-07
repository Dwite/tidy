//! The file stores, under one root:
//!
//! - `<root>/device-key`: 32 random bytes and their SHA-256 check, made once, when the root holds
//!   no phone directory yet. A phone's directory is named by the first 32 hex digits of SHA-256
//!   over a fixed label, this key and the UDID in lowercase. So no path holds a UDID, one phone
//!   has one directory whatever case a transport reports, and a name says nothing outside its
//!   root. A root that holds a phone directory and no key, or a key that does not check, fails
//!   closed ([`StoreError::MissingKey`], [`StoreError::BadKey`]): a new key would name every
//!   phone anew, and hide its journals and its lock.
//! - `<root>/<phone>/write.lock`: an OS advisory lock (`File::try_lock`). The OS drops it when
//!   the process dies.
//! - `<root>/<phone>/journal/<apply>.log`: `begin` writes the intent to a temp file, syncs it and
//!   links it to the journal's name only if no journal has that name. So a published journal
//!   always holds its whole intent. `append` cuts a torn last line off, appends, syncs and reads
//!   it back.
//! - `<root>/<phone>/pins.ledger`: a new temp file, synced, then renamed over the old one.
//!
//! A store resolves its configured root when it opens. The lock and all store files use
//! that canonical path. If the configured path stops resolving to the same directory,
//! store operations fail closed. Unix checks the device and inode of the open root directory.
//! Windows checks the canonical path and cannot detect a replacement at that same path.
//!
//! Durability. On Unix a record is synced (`fsync`) before `begin` or `append` returns. `begin`,
//! the pin book's `save` and a new key also sync every directory from the one that holds the new
//! name up to the file system's root (by the canonical path), each time, not only when the call
//! made the directory: a process that died after it made a directory and before it synced its
//! parent left a name that is not durable yet, and the next call makes it so before an intent
//! counts. The chain goes past the root's parent because a dead process may have made any
//! missing ancestor of a nested root, and nothing records which ones existed before; a few
//! directory syncs per call are cheaper than a durable record of that. An ancestor that cannot
//! be opened fails the call: no intent counts on a name that may not survive. On Windows a file's own
//! data is flushed (`sync_all` is `FlushFileBuffers`), but no directory is: after a power loss a
//! new journal, directory or pin book name may be missing even though the call returned. That is
//! weaker than on Unix: an intent can be lost, and with it the block on new writes. tidy ships
//! writes on macOS only, and Windows builds keep it compiling and tested.
//!
//! On Unix every directory is `0700` and every file `0600`: the pin book holds app ids. Other
//! targets get the platform's defaults.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use tidy_core::{PinBook, Record, Udid, append_point, begins_journal, decode_journal};

use crate::store::{ApplyId, Journals, Locks, PinLedger, StoreError, WriteLock, confirm};

/// No store file is larger. A bigger one is not ours.
const MAX_FILE: u64 = 1 << 20;

/// All three stores under one directory. See the module docs. `Debug` shows the length of the
/// root only: a path may name the user, and a caller may put a UDID in it.
#[derive(Clone)]
pub struct FileStore {
    configured_root: PathBuf,
    root: PathBuf,
    #[cfg(unix)]
    root_dir: Arc<File>,
}

impl std::fmt::Debug for FileStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "FileStore {{ root: <{} bytes> }}",
            self.configured_root.as_os_str().len()
        )
    }
}

impl FileStore {
    /// Open the store, creating missing directories. Keep this store or a clone for all
    /// operations under its write lock.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let configured_root = std::path::absolute(root.into())?;
        private_dirs(&configured_root)?;
        let root = std::fs::canonicalize(&configured_root)?;
        #[cfg(unix)]
        let root_dir = Arc::new(File::open(&root)?);
        let store = Self {
            configured_root,
            root,
            #[cfg(unix)]
            root_dir,
        };
        store.check_root()?;
        Ok(store)
    }

    fn check_root(&self) -> Result<(), StoreError> {
        let current =
            std::fs::canonicalize(&self.configured_root).map_err(|_| StoreError::RootChanged)?;
        if current != self.root {
            return Err(StoreError::RootChanged);
        }
        let current = std::fs::symlink_metadata(current).map_err(|_| StoreError::RootChanged)?;
        if !current.is_dir() {
            return Err(StoreError::RootChanged);
        }
        #[cfg(unix)]
        {
            // The open directory also prevents reuse of its inode while this store lives.
            let opened = self.root_dir.metadata()?;
            if (opened.dev(), opened.ino()) != (current.dev(), current.ino()) {
                return Err(StoreError::RootChanged);
            }
        }
        Ok(())
    }

    /// The directory of `udid`: an opaque name, see the module docs.
    fn phone(&self, udid: &Udid) -> Result<PathBuf, StoreError> {
        let key = self.device_key()?;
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

    /// The key of the root. A root with no phone directory gets one; see the module docs. Two
    /// processes that make it at once agree: the key goes to a temp file first and is linked to
    /// its name only if no key is there. A phone directory is only ever made after the key is
    /// linked and synced, so a phone directory with no key means the key was lost.
    fn device_key(&self) -> Result<[u8; 32], StoreError> {
        self.check_root()?;
        let path = self.root.join("device-key");
        if let Some(bytes) = read_capped(&path)? {
            return key_of(&bytes);
        }
        if holds_phones(&self.root)? {
            // Another process may have linked its key since the read.
            return match read_capped(&path)? {
                Some(bytes) => key_of(&bytes),
                None => Err(StoreError::MissingKey),
            };
        }
        private_dirs(&self.root)?;
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|_| StoreError::Io(io::ErrorKind::Other))?;
        let tmp = self.root.join(temp_name("device-key"));
        let made = (|| -> Result<(), StoreError> {
            let mut f = private_options().write(true).create_new(true).open(&tmp)?;
            f.write_all(&key)?;
            f.write_all(&key_check(&key))?;
            f.sync_all()?;
            self.check_root()?;
            match std::fs::hard_link(&tmp, &path) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e.into()),
                _ => Ok(()),
            }
        })();
        let _ = std::fs::remove_file(&tmp);
        made?;
        #[cfg(unix)]
        self.sync_up(&self.root)?;
        // Another process may have linked its key first: the one on disk counts.
        key_of(&read_capped(&path)?.ok_or(StoreError::MissingKey)?)
    }

    /// Sync `dir` and every directory above it up to the file system's root (Unix), by its
    /// canonical path: every name on the path to a new file is durable when this returns,
    /// whoever made it, also an ancestor of the root. See the module docs.
    #[cfg(unix)]
    fn sync_up(&self, dir: &Path) -> io::Result<()> {
        debug_assert!(dir.starts_with(&self.root));
        let dir = std::fs::canonicalize(dir)?;
        let mut at = Some(dir.as_path());
        while let Some(d) = at {
            sync_dir(d)?;
            at = d.parent();
        }
        Ok(())
    }
}

/// The label of the device key's check.
const KEY_LABEL: &[u8] = b"tidy-device-key-1\0";

/// SHA-256 over the label and `key`.
fn key_check(key: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(KEY_LABEL);
    h.update(key);
    h.finalize().into()
}

/// The key of a `device-key` file: 32 bytes and their check, nothing else.
fn key_of(bytes: &[u8]) -> Result<[u8; 32], StoreError> {
    let (key, check) = bytes.split_at_checked(32).ok_or(StoreError::BadKey)?;
    let key: [u8; 32] = key.try_into().map_err(|_| StoreError::BadKey)?;
    if check == key_check(&key) {
        Ok(key)
    } else {
        Err(StoreError::BadKey)
    }
}

/// Whether `root` holds a phone directory: a name of 32 lowercase hex digits.
fn holds_phones(root: &Path) -> Result<bool, StoreError> {
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let name = entry?.file_name();
        let phone = name.to_str().is_some_and(|n| {
            n.len() == 32 && n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        });
        if phone {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A temp file name no other call of any process uses at the same time. It starts with a dot
/// and does not end in `.log`, so no listing takes it for a store file.
pub(crate) fn temp_name(what: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!(".{what}-{}-{n}.tmp", std::process::id())
}

/// The parent of `p`, `.` for a relative path with one part.
#[cfg(unix)]
fn non_empty_parent(p: &Path) -> &Path {
    p.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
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
pub(crate) fn private_options() -> OpenOptions {
    let mut o = OpenOptions::new();
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o
}

#[cfg(not(unix))]
pub(crate) fn private_options() -> OpenOptions {
    OpenOptions::new()
}

/// Make `dir` and every missing parent, one at a time, each private. On Unix the parent of each
/// new directory is synced, so the new name survives a crash.
pub(crate) fn private_dirs(dir: &Path) -> io::Result<()> {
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
        sync_dir(non_empty_parent(d))?;
    }
    Ok(())
}

/// Make the names in `dir` durable: a new file, a new directory, a rename. See the module docs
/// for Windows.
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(test)]
    tests::SYNCED.with(|s| s.borrow_mut().push(dir.to_path_buf()));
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
pub(crate) fn read_capped(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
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
            Ok(()) => {
                self.check_root()?;
                Ok(Some(WriteLock::new(file)))
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

impl Journals for FileStore {
    fn begin(&self, udid: &Udid, apply: &ApplyId, record: &Record) -> Result<(), StoreError> {
        begins_journal(record)?;
        let dir = self.journal_dir(udid)?;
        private_dirs(&dir)?;
        let path = dir.join(format!("{}.log", apply.as_str()));
        // The whole intent first, under a temp name; the journal's name only once it is synced.
        let tmp = dir.join(temp_name(apply.as_str()));
        let written = (|| {
            let mut f = private_options().write(true).create_new(true).open(&tmp)?;
            f.write_all(record.encode().as_bytes())?;
            f.sync_all()
        })();
        let linked = written.map_err(StoreError::from).and_then(|()| {
            #[cfg(all(test, unix))]
            tests::before_write_root_check();
            self.check_root()?;
            std::fs::hard_link(&tmp, &path).map_err(StoreError::from)
        });
        let _ = std::fs::remove_file(&tmp);
        match linked {
            Err(StoreError::Io(io::ErrorKind::AlreadyExists)) => return Err(StoreError::Exists),
            r => r?,
        }
        #[cfg(unix)]
        self.sync_up(&dir)?;
        confirm(&read_capped(&path)?.unwrap_or_default(), record)
    }

    fn append(&self, udid: &Udid, apply: &ApplyId, record: &Record) -> Result<(), StoreError> {
        let path = self.journal_path(udid, apply)?;
        let mut f = private_options().read(true).write(true).open(&path)?;
        let bytes = read_all(&mut f)?;
        let at = append_point(&bytes, record)?;
        #[cfg(all(test, unix))]
        tests::before_write_root_check();
        self.check_root()?;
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
        let written = (|| -> Result<(), StoreError> {
            let mut f = private_options().write(true).create_new(true).open(&tmp)?;
            f.write_all(book.encode().as_bytes())?;
            f.sync_all()?;
            drop(f);
            #[cfg(all(test, unix))]
            tests::before_write_root_check();
            self.check_root()?;
            std::fs::rename(&tmp, dir.join("pins.ledger")).map_err(StoreError::from)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written?;
        #[cfg(unix)]
        self.sync_up(&dir)?;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::cell::RefCell;
    use std::os::unix::fs::symlink;

    use tidy_core::{Ended, Looks, RawReply, Session, pending};

    use super::*;

    thread_local! {
        /// Every directory `sync_dir` synced on this thread.
        pub(super) static SYNCED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
        static BEFORE_WRITE_ROOT_CHECK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    /// Retarget the root link after the initial check without timing another thread.
    pub(super) fn before_write_root_check() {
        let hook = BEFORE_WRITE_ROOT_CHECK.take();
        if let Some(hook) = hook {
            hook();
        }
    }

    struct RootLink(PathBuf);

    impl RootLink {
        fn new() -> Self {
            let path = std::env::temp_dir().join(temp_name("tidy-engine-root-link"));
            std::fs::create_dir(&path).unwrap();
            let base = Self(path);
            std::fs::create_dir(base.0.join("original")).unwrap();
            std::fs::create_dir(base.0.join("other")).unwrap();
            symlink(base.0.join("original"), base.0.join("alias")).unwrap();
            base
        }

        fn store(&self) -> FileStore {
            FileStore::new(self.0.join("alias")).unwrap()
        }

        fn original(&self) -> FileStore {
            FileStore::new(self.0.join("original")).unwrap()
        }

        fn retarget_before_write(&self) {
            let alias = self.0.join("alias");
            let replacement = self.0.join("replacement");
            symlink(self.0.join("other"), &replacement).unwrap();
            BEFORE_WRITE_ROOT_CHECK.set(Some(Box::new(move || {
                std::fs::rename(replacement, alias).unwrap();
            })));
        }
    }

    impl Drop for RootLink {
        fn drop(&mut self) {
            BEFORE_WRITE_ROOT_CHECK.take();
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn udid() -> Udid {
        Udid::parse("0000000a-000000000000000b").unwrap()
    }

    /// Every directory synced on this thread since the last clear, by its canonical path.
    fn synced_dirs() -> Vec<PathBuf> {
        SYNCED.with(|s| {
            s.borrow()
                .iter()
                .map(|p| std::fs::canonicalize(p).unwrap())
                .collect()
        })
    }

    fn intent() -> Record {
        let d = |n: u8| tidy_core::ContentDigest::from_hex(&format!("{n:02x}").repeat(32));
        Record::Intent {
            kind: tidy_core::WriteKind::Apply,
            source: None,
            backup: tidy_core::BackupId::parse("b").unwrap(),
            payload: [3; 32],
            before: d(1).unwrap(),
            target: d(2).unwrap(),
            grid: tidy_core::GridDigest::from_hex(&"05".repeat(32)).unwrap(),
            pins_only: false,
            limits: vec![tidy_core::Unverifiable::HiddenPages],
            settle: tidy_core::ApplyConfig::default().settle_policy(),
        }
    }

    #[test]
    fn root_change_during_begin_is_reported() {
        let root = RootLink::new();
        let store = root.store();
        let udid = udid();
        let _lock = store.try_lock(&udid).unwrap().unwrap();
        let apply = ApplyId::parse("a1").unwrap();

        root.retarget_before_write();
        let result = store.begin(&udid, &apply, &intent());
        assert!(matches!(result, Err(StoreError::RootChanged)), "{result:?}");
        assert_eq!(
            root.original().applies(&udid).unwrap(),
            Vec::<ApplyId>::new()
        );
        // The intent's temp file went too: nothing of the refused begin is left in the
        // original store's phone directory.
        let phone = root.original().phone(&udid).unwrap();
        assert_eq!(files_under(&phone), vec![phone.join("write.lock")]);
        assert_eq!(files_under(&root.0.join("other")), Vec::<PathBuf>::new());
    }

    /// Every file under `dir`, at any depth, sorted. Directories are left out.
    fn files_under(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            for entry in std::fs::read_dir(&d).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    todo.push(path);
                } else {
                    out.push(path);
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn root_change_during_save_is_reported() {
        let root = RootLink::new();
        let store = root.store();
        let udid = udid();
        let _lock = store.try_lock(&udid).unwrap().unwrap();
        let empty = PinBook::new(udid.clone());
        store.save(&empty).unwrap();
        let path = root.original().phone(&udid).unwrap().join("pins.ledger");
        let before = std::fs::read(&path).unwrap();

        let mut icon = plist::Dictionary::new();
        icon.insert("displayIdentifier".to_owned(), "test.icon".into());
        let doc = plist::Value::Array(vec![
            plist::Value::Array(Vec::new()),
            plist::Value::Array(vec![plist::Value::Dictionary(icon)]),
        ]);
        let mut bytes = Vec::new();
        doc.to_writer_binary(&mut bytes).unwrap();
        let reply = RawReply::parse(bytes.into()).unwrap();
        let (session, _) = Session::read(&reply, Arc::default(), &Looks::new()).unwrap();
        let mut book = empty;
        book.mark_pending(session.layout());
        assert!(!book.is_empty());

        root.retarget_before_write();
        let result = store.save(&book);
        assert!(matches!(result, Err(StoreError::RootChanged)), "{result:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn root_change_during_append_is_reported() {
        let root = RootLink::new();
        let store = root.store();
        let udid = udid();
        let _lock = store.try_lock(&udid).unwrap().unwrap();
        let apply = ApplyId::parse("a1").unwrap();
        store.begin(&udid, &apply, &intent()).unwrap();
        let path = root.original().journal_path(&udid, &apply).unwrap();
        let before = std::fs::read(&path).unwrap();

        root.retarget_before_write();
        let result = store.append(&udid, &apply, &Record::End(Ended::Failed));
        assert!(matches!(result, Err(StoreError::RootChanged)), "{result:?}");
        assert!(pending(&root.original().records(&udid, &apply).unwrap()).is_some());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// Review round 2 (PR 14), finding 6: a parent was synced only by the call that made its
    /// child, so a process that died between the two left a name the next one took as durable.
    /// Every `begin` syncs the whole chain up to the root's parent, on every call.
    #[test]
    fn every_begin_syncs_the_directory_chain() {
        let base = std::env::temp_dir().join(format!("tidy-engine-chain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("store");
        let udid = udid();
        FileStore::new(&root)
            .unwrap()
            .begin(&udid, &ApplyId::parse("a1").unwrap(), &intent())
            .unwrap();
        // Another process: every directory is there, and it made none of them.
        let f = FileStore::new(&root).unwrap();
        let journal = f.journal_dir(&udid).unwrap();
        SYNCED.with(|s| s.borrow_mut().clear());
        f.begin(&udid, &ApplyId::parse("a2").unwrap(), &intent())
            .unwrap();
        let synced = synced_dirs();
        let phone = journal.parent().unwrap().to_path_buf();
        for dir in [&journal, &phone, &root, &base] {
            let dir = std::fs::canonicalize(dir).unwrap();
            assert!(synced.contains(&dir), "{} not synced", dir.display());
        }
        SYNCED.with(|s| s.borrow_mut().clear());
        f.save(&PinBook::new(udid.clone())).unwrap();
        let synced = synced_dirs();
        for dir in [&phone, &root, &base] {
            let dir = std::fs::canonicalize(dir).unwrap();
            assert!(synced.contains(&dir), "save: {} not synced", dir.display());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Review round 3 (PR 14), finding 5: a nested root whose ancestor a dead process made. A
    /// retry synced up to the root's parent only, so the name of that ancestor in its own parent
    /// was not durable. Every call syncs the chain up to the file system's root.
    #[test]
    fn r3_a_nested_root_syncs_every_ancestor() {
        let base = std::env::temp_dir().join(format!("tidy-engine-nest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("a").join("b").join("store");
        let udid = udid();
        FileStore::new(&root)
            .unwrap()
            .begin(&udid, &ApplyId::parse("a1").unwrap(), &intent())
            .unwrap();
        SYNCED.with(|s| s.borrow_mut().clear());
        FileStore::new(&root)
            .unwrap()
            .begin(&udid, &ApplyId::parse("a2").unwrap(), &intent())
            .unwrap();
        let synced = synced_dirs();
        let mut at = Some(std::fs::canonicalize(&root).unwrap());
        while let Some(dir) = at {
            assert!(synced.contains(&dir), "{} not synced", dir.display());
            at = dir.parent().map(Path::to_path_buf);
        }
        // The pin book and a new key sync the same chain.
        SYNCED.with(|s| s.borrow_mut().clear());
        FileStore::new(&root)
            .unwrap()
            .save(&PinBook::new(udid.clone()))
            .unwrap();
        let synced = synced_dirs();
        assert!(
            synced.contains(&std::fs::canonicalize(&base).unwrap()),
            "save"
        );
        let fresh = base.join("c").join("d").join("store");
        SYNCED.with(|s| s.borrow_mut().clear());
        FileStore::new(&fresh).unwrap().device_key().unwrap();
        let synced = synced_dirs();
        assert!(
            synced.contains(&std::fs::canonicalize(&base).unwrap()),
            "key"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
