//! Private files: nobody but the owner can read them, at any point, and nothing is ever overwritten.
//!
//! Unix only. The modes below are the privacy control, and Windows has no equivalent here, so the backup
//! store does not exist on other targets (tidy ships on macOS only).

use std::ffi::OsString;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Creates `path` and any missing parents, each `0700`. An existing directory keeps its mode.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Writes `bytes` to the first of `names` (file names in `dir`) that does not exist yet, and returns its
/// path. An existing file is never touched.
///
/// `dir` is created `0700`. The bytes go to a new temp file with a unique name, created with `O_EXCL` and
/// mode `0600` before the first byte is written, then synced. The temp file is published with `link`,
/// which fails when the name exists, so two writers never share a temp file and never replace each
/// other's backup. The temp name is removed afterwards and `dir` is synced, so the new name survives a
/// crash. Any failure removes the temp file.
pub fn write_private_new(
    dir: &Path,
    bytes: &[u8],
    names: impl IntoIterator<Item = OsString>,
) -> io::Result<PathBuf> {
    create_private_dir(dir)?;
    let (tmp, mut file) = create_temp(dir)?;
    let published = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        for name in names {
            let path = dir.join(name);
            match std::fs::hard_link(&tmp, &path) {
                Ok(()) => return Ok(path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "every candidate name is taken",
        ))
    })();
    let removed = std::fs::remove_file(&tmp);
    let path = published?;
    removed?;
    File::open(dir)?.sync_all()?;
    Ok(path)
}

/// A new, empty `0600` file with a name no other writer uses.
fn create_temp(dir: &Path) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".tidy-{}-{n}.tmp", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
        {
            Ok(file) => return Ok((tmp, file)),
            // A stale temp file from an earlier process with the same pid. Leave it, take the next name.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Barrier};

    use super::*;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tidy-device-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn names(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut out: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        out.sort();
        out
    }

    #[test]
    fn file_is_0600_and_dirs_are_0700() {
        let root = scratch("private-modes");
        let dir = root.join("a");
        let file = write_private_new(&dir, b"hello", names(&["b.bin"])).unwrap();
        assert_eq!(file, dir.join("b.bin"));
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(entries(&dir), ["b.bin"], "no temp file is left");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_existing_file_is_never_overwritten() {
        let root = scratch("private-keep-file");
        let first = write_private_new(&root, b"first", names(&["x", "y"])).unwrap();
        let second = write_private_new(&root, b"second", names(&["x", "y"])).unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"first");
        assert_eq!(std::fs::read(&second).unwrap(), b"second");
        let err = write_private_new(&root, b"third", names(&["x", "y"])).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            entries(&root),
            ["x", "y"],
            "a failed write leaves no temp file"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_stale_temp_file_is_left_alone() {
        let root = scratch("private-stale");
        create_private_dir(&root).unwrap();
        let stale = root.join(format!(".tidy-{}-0.tmp", std::process::id()));
        std::fs::write(&stale, b"old").unwrap();
        write_private_new(&root, b"new", names(&["x"])).unwrap();
        assert_eq!(std::fs::read(&stale).unwrap(), b"old");
        assert_eq!(std::fs::read(root.join("x")).unwrap(), b"new");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn racing_writers_each_keep_their_own_file() {
        let root = scratch("private-race");
        create_private_dir(&root).unwrap();
        let writers = 16;
        let start = Arc::new(Barrier::new(writers));
        let handles: Vec<_> = (0..writers)
            .map(|i| {
                let root = root.clone();
                let start = start.clone();
                std::thread::spawn(move || {
                    let body = format!("writer {i}").repeat(1000);
                    let candidates: Vec<OsString> =
                        (0..writers).map(|n| format!("b-{n}").into()).collect();
                    start.wait();
                    let path = write_private_new(&root, body.as_bytes(), candidates).unwrap();
                    (path, body)
                })
            })
            .collect();
        let results: Vec<(PathBuf, String)> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();
        for (path, body) in &results {
            assert_eq!(std::fs::read_to_string(path).unwrap(), *body);
        }
        assert_eq!(
            entries(&root).len(),
            writers,
            "one file per writer, no temp left"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn existing_directory_mode_is_kept() {
        let root = scratch("private-keep");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_private_new(&root, b"x", names(&["f"])).unwrap();
        assert_eq!(mode(&root), 0o755);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
