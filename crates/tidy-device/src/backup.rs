//! The backup store: every raw `getIconState` reply, byte for byte, in private files.
//!
//! Layout: `<root>/<udid>/icon-state-<unix ms>.plist`. The file is the exact reply the phone sent (P33),
//! never a re-encode. Directories are `0700`, files `0600`, and a write goes through a unique temp file,
//! `fsync` and an atomic no-overwrite publish (see [`write_private_new`]). A backup is never overwritten:
//! a name clash, also with a concurrent writer, gets a numeric suffix.
//!
//! Unix only: the file modes are the privacy control. tidy ships on macOS only, and on other targets the
//! store does not exist, so no code path writes phone data without private permissions.
//!
//! The store does blocking file I/O on small files. Call it from `spawn_blocking` if the caller cares.
//!
//! A backup path holds the UDID, so the store hands it out as a [`BackupPath`], which never prints it.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use tidy_core::{BackupId, Backups, Device, DeviceError, RawError, RawReply, Udid, error_envelope};

use crate::private::write_private_new;

const PREFIX: &str = "icon-state-";
const SUFFIX: &str = ".plist";

/// Numeric suffixes tried for backups taken in the same millisecond.
const MAX_SAME_INSTANT: u32 = 10_000;

/// Why a backup call failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BackupError {
    #[error("backup file I/O failed: {0}")]
    Io(#[from] io::Error),
    /// The reply is an error envelope. It is not a state, so it is not worth keeping.
    #[error("the reply is a device error, not an icon state")]
    NotAState,
    #[error("backup file is not a usable plist: {0}")]
    Unreadable(#[from] RawError),
    /// `identify` reported another phone than the one the session was opened for.
    #[error("the phone is not the one this session was opened for")]
    WrongPhone,
    #[error(transparent)]
    Device(#[from] DeviceError),
}

/// Where one backup is. The path holds the phone's UDID, so `Debug` and `Display` show only the
/// length of the path. [`BackupPath::as_path`] gives the path, for file operations.
///
/// The store hands out the paths of its own backups. [`BackupPath::from_user_path`] takes a file
/// the user picked, such as a backup they renamed or exported, for [`BackupStore::load`].
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BackupPath(PathBuf);

impl BackupPath {
    /// A backup file the user picked. Any path: [`BackupStore::load`] checks the size and the
    /// plist, as for a path from the store.
    pub fn from_user_path(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// The path, for file operations. Never for a message: it names the phone.
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

impl fmt::Debug for BackupPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BackupPath(<{} bytes>)", self.0.as_os_str().len())
    }
}

impl fmt::Display for BackupPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// A directory of backups, one subdirectory per phone.
///
/// The root is the user's choice and may name the phone, so `Debug` shows only its length.
#[derive(Clone)]
pub struct BackupStore {
    root: PathBuf,
}

impl fmt::Debug for BackupStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "BackupStore {{ root: <{} bytes> }}",
            self.root.as_os_str().len()
        )
    }
}

impl BackupStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn dir(&self, udid: &Udid) -> PathBuf {
        // `Udid` allows only hex digits and dashes, so this cannot leave `root`.
        self.root.join(udid.as_str())
    }

    /// Saves the exact bytes of `reply` and returns where. `at` names the file.
    pub fn save_icon_state(
        &self,
        udid: &Udid,
        reply: &RawReply,
        at: SystemTime,
    ) -> Result<BackupPath, BackupError> {
        if error_envelope(reply).is_some() {
            return Err(BackupError::NotAState);
        }
        let ms = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let names = (0..MAX_SAME_INSTANT).map(|n| -> OsString {
            if n == 0 {
                format!("{PREFIX}{ms:015}{SUFFIX}").into()
            } else {
                format!("{PREFIX}{ms:015}-{n}{SUFFIX}").into()
            }
        });
        Ok(BackupPath(write_private_new(
            &self.dir(udid),
            reply.bytes(),
            names,
        )?))
    }

    /// Backups of one phone, oldest first. A phone with none gives an empty list.
    pub fn list(&self, udid: &Udid) -> Result<Vec<BackupPath>, BackupError> {
        let entries = match std::fs::read_dir(self.dir(udid)) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut found = Vec::new();
        for entry in entries {
            let path = entry?.path();
            let ours = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(PREFIX) && n.ends_with(SUFFIX));
            if ours {
                found.push(BackupPath(path));
            }
        }
        found.sort();
        Ok(found)
    }

    /// Reads a backup back: one from this store, or a file from
    /// [`BackupPath::from_user_path`]. The size is checked before the file is read, and the file
    /// must be a binary plist within the decode limits.
    pub fn load(&self, path: &BackupPath) -> Result<RawReply, BackupError> {
        let path = path.as_path();
        let limits = tidy_core::DecodeLimits::default();
        let len = std::fs::metadata(path)?.len();
        if usize::try_from(len).map_or(true, |l| l > limits.max_bytes) {
            return Err(RawError::TooLarge {
                len: usize::try_from(len).unwrap_or(usize::MAX),
                max: limits.max_bytes,
            }
            .into());
        }
        Ok(RawReply::parse_with(
            Bytes::from(std::fs::read(path)?),
            &limits,
        )?)
    }
}

/// The engine's backup port. A [`BackupId`] is the file name in the phone's directory; only names
/// this store writes load.
impl Backups for BackupStore {
    type Error = BackupError;

    fn save(&self, udid: &Udid, reply: &RawReply, at: SystemTime) -> Result<BackupId, BackupError> {
        let path = self.save_icon_state(udid, reply, at)?;
        path.as_path()
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| BackupId::parse(n).ok())
            .ok_or_else(|| io::Error::other("a backup name is not an id").into())
    }

    fn load(&self, udid: &Udid, id: &BackupId) -> Result<RawReply, BackupError> {
        let name = id.as_str();
        if !(name.starts_with(PREFIX) && name.ends_with(SUFFIX)) {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        BackupStore::load(self, &BackupPath(self.dir(udid).join(name)))
    }
}

/// Reads the icon state and saves it before returning it. Nothing else happens to the phone.
///
/// The phone's own UDID, from `identify`, must match `info()`. That keeps a backup out of the wrong
/// directory when a phone is swapped under a session.
pub async fn read_and_backup<D: Device>(
    device: &D,
    store: &BackupStore,
    at: SystemTime,
) -> Result<(RawReply, BackupPath), BackupError> {
    let who = device.identify().await?;
    if !who.same_device(&device.info().udid) {
        return Err(BackupError::WrongPhone);
    }
    let reply = device.read_icon_state().await?;
    let path = store.save_icon_state(&who, &reply, at)?;
    Ok((reply, path))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn udid() -> Udid {
        Udid::parse("00000000-0000000000000000").unwrap()
    }

    /// A phone reply is a binary plist: `body` is written as one.
    fn reply(body: &str) -> RawReply {
        let doc = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">{body}</plist>"
        );
        let value: plist::Value = plist::from_bytes(doc.as_bytes()).unwrap();
        let mut bin = Vec::new();
        value.to_writer_binary(&mut bin).unwrap();
        RawReply::parse(Bytes::from(bin)).unwrap()
    }

    fn store(name: &str) -> (BackupStore, PathBuf) {
        let root = std::env::temp_dir().join(format!("tidy-device-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        (BackupStore::new(&root), root)
    }

    #[test]
    fn saves_exact_bytes_and_loads_them_back() {
        let (s, root) = store("backup-exact");
        // Fractional date and odd whitespace: a re-encode would change both. The fraction (3/8 s)
        // reads back on every platform.
        let r = reply("<array>\n <date>2026-11-30T10:11:12.375Z</date>\n</array>");
        let at = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let path = s.save_icon_state(&udid(), &r, at).unwrap();
        assert_eq!(std::fs::read(path.as_path()).unwrap(), r.bytes().as_ref());
        assert_eq!(s.load(&path).unwrap(), r);
        assert_eq!(
            path.as_path().file_name().unwrap().to_str().unwrap(),
            "icon-state-001700000000123.plist"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn same_instant_does_not_overwrite() {
        let (s, root) = store("backup-clash");
        let at = UNIX_EPOCH + Duration::from_secs(5);
        let a = s.save_icon_state(&udid(), &reply("<array/>"), at).unwrap();
        let b = s
            .save_icon_state(&udid(), &reply("<array><string>x</string></array>"), at)
            .unwrap();
        assert_ne!(a, b);
        assert_eq!(
            std::fs::read(a.as_path()).unwrap(),
            reply("<array/>").bytes().as_ref()
        );
        let listed = s.list(&udid()).unwrap();
        assert_eq!(listed.len(), 2);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn racing_saves_at_the_same_instant_keep_every_backup() {
        let (s, root) = store("backup-race");
        let writers = 16;
        let start = std::sync::Arc::new(std::sync::Barrier::new(writers));
        let at = UNIX_EPOCH + Duration::from_secs(7);
        let handles: Vec<_> = (0..writers)
            .map(|i| {
                let s = s.clone();
                let start = start.clone();
                std::thread::spawn(move || {
                    let body = format!("<array><string>{}</string></array>", "x".repeat(i * 500));
                    let r = reply(&body);
                    start.wait();
                    (s.save_icon_state(&udid(), &r, at).unwrap(), r)
                })
            })
            .collect();
        let saved: Vec<(BackupPath, RawReply)> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();
        let mut paths: Vec<&BackupPath> = saved.iter().map(|(p, _)| p).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), writers, "two writers got the same name");
        for (path, r) in &saved {
            assert_eq!(std::fs::read(path.as_path()).unwrap(), r.bytes().as_ref());
        }
        assert_eq!(s.list(&udid()).unwrap().len(), writers);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn list_is_oldest_first_and_empty_for_a_new_phone() {
        let (s, root) = store("backup-list");
        assert_eq!(s.list(&udid()).unwrap(), Vec::<BackupPath>::new());
        let late = s
            .save_icon_state(
                &udid(),
                &reply("<array/>"),
                UNIX_EPOCH + Duration::from_secs(9),
            )
            .unwrap();
        let early = s
            .save_icon_state(
                &udid(),
                &reply("<array/>"),
                UNIX_EPOCH + Duration::from_secs(2),
            )
            .unwrap();
        assert_eq!(s.list(&udid()).unwrap(), vec![early, late]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_port_saves_and_loads_by_file_name_only() {
        let (s, root) = store("backup-port");
        let r = reply("<array><string>x</string></array>");
        let id = Backups::save(&s, &udid(), &r, UNIX_EPOCH + Duration::from_secs(3)).unwrap();
        assert_eq!(id.as_str(), "icon-state-000000000003000.plist");
        assert_eq!(Backups::load(&s, &udid(), &id).unwrap(), r);
        let other = BackupId::parse("pins.ledger").unwrap();
        assert!(Backups::load(&s, &udid(), &other).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn error_envelope_is_not_saved() {
        let (s, root) = store("backup-envelope");
        let r = reply("<dict><key>error</key><string>x</string></dict>");
        let err = s.save_icon_state(&udid(), &r, UNIX_EPOCH).unwrap_err();
        assert!(matches!(err, BackupError::NotAState));
        assert!(!root.exists());
    }

    #[test]
    fn files_are_0600_and_dirs_0700() {
        use std::os::unix::fs::PermissionsExt;
        let (s, root) = store("backup-modes");
        let path = s
            .save_icon_state(&udid(), &reply("<array/>"), UNIX_EPOCH)
            .unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(path.as_path()), 0o600);
        assert_eq!(mode(path.as_path().parent().unwrap()), 0o700);
        assert_eq!(mode(&root), 0o700);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_backup_path_never_prints_the_udid() {
        let (s, root) = store("backup-print");
        let u = Udid::parse("00008110-001A2B3C4D5E6F70").unwrap();
        let path = s
            .save_icon_state(&u, &reply("<array/>"), UNIX_EPOCH)
            .unwrap();
        assert!(path.as_path().to_str().unwrap().contains(u.as_str()));
        let n = path.as_path().as_os_str().len();
        for shown in [format!("{path}"), format!("{path:?}"), format!("{path:#?}")] {
            assert_eq!(shown, format!("BackupPath(<{n} bytes>)"));
        }
        let listed = format!("{:?}", s.list(&u).unwrap());
        assert!(!listed.contains("6F70"), "{listed}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_store_never_prints_its_root() {
        let root = std::env::temp_dir().join("00008110-001A2B3C4D5E6F70");
        let s = BackupStore::new(&root);
        let n = root.as_os_str().len();
        for shown in [format!("{s:?}"), format!("{s:#?}")] {
            assert_eq!(shown, format!("BackupStore {{ root: <{n} bytes> }}"));
        }
    }

    #[test]
    fn a_renamed_backup_loads_from_the_users_path() {
        let (s, root) = store("backup-user-path");
        let r = reply("<array><string>x</string></array>");
        let saved = s.save_icon_state(&udid(), &r, UNIX_EPOCH).unwrap();
        let renamed = root.join("exported home screen.plist");
        std::fs::rename(saved.as_path(), &renamed).unwrap();
        let picked = BackupPath::from_user_path(&renamed);
        assert_eq!(s.load(&picked).unwrap(), r);
        // A file the user picked gets the same checks as one from the store.
        std::fs::write(&renamed, b"<plist version=\"1.0\"><array/></plist>").unwrap();
        assert!(matches!(
            s.load(&picked),
            Err(BackupError::Unreadable(RawError::NotBinary))
        ));
        // Sparse: the size check runs before any read.
        let limits = tidy_core::DecodeLimits::default();
        let over = u64::try_from(limits.max_bytes).unwrap() + 1;
        std::fs::File::create(&renamed)
            .unwrap()
            .set_len(over)
            .unwrap();
        assert!(matches!(
            s.load(&picked),
            Err(BackupError::Unreadable(RawError::TooLarge { .. }))
        ));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
