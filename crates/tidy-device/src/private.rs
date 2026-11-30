//! Private files: nobody but the owner can read them, at any point.

use std::ffi::OsString;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// Creates `path` and any missing parents, each `0700` on Unix. An existing directory keeps its mode.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut dir = DirBuilder::new();
    dir.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.create(path)
}

/// Writes `bytes` to `path` so that no other user can read them at any point, and so that a failed write
/// leaves an existing `path` untouched.
///
/// The parent directory is created `0700`. The bytes go to a temp file in the same directory, opened
/// `0600` before the first byte is written, then synced and renamed over `path`. `mode` only applies when a
/// file is new, so a stale temp file from an earlier failure is narrowed to `0600` first. On Unix the
/// parent directory is synced after the rename, so the new name survives a crash.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        create_private_dir(parent)?;
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let mut tmp_name = OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);

    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    if let Some(parent) = parent {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tidy-device-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn file_is_0600_and_dirs_are_0700() {
        let root = scratch("private-modes");
        let file = root.join("a").join("b.bin");
        write_private(&file, b"hello").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&root.join("a")), 0o700);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn stale_wide_temp_file_is_narrowed_and_replaced() {
        let root = scratch("private-stale");
        create_private_dir(&root).unwrap();
        let tmp = root.join(".x.bin.tmp");
        std::fs::write(&tmp, b"old secret").unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        let file = root.join("x.bin");
        write_private(&file, b"new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(mode(&file), 0o600);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn existing_directory_mode_is_kept() {
        let root = scratch("private-keep");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_private(&root.join("f"), b"x").unwrap();
        assert_eq!(mode(&root), 0o755);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
