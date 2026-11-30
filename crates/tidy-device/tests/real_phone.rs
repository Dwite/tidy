//! Read-only run against a phone on USB. The phone test is ignored by default; the scratch tests always
//! run. `cargo test -p tidy-device --test real_phone -- --ignored --nocapture`.
//!
//! It reads the state, the inventory and the metrics, saves the state in a private temp directory outside
//! the checkout, and prints counts only. The directory is removed when the test ends, also on failure. It
//! never prints a UDID, a name, an app id or a folder name, and it writes nothing to the phone. Do not
//! paste a backup file anywhere.
#![cfg(unix)]

use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use tidy_core::{Device, Grid};
use tidy_device::{BackupStore, IdeviceDevice, read_and_backup};

/// A new private scratch directory outside the checkout. Dropping it removes it, so a failed run leaves
/// nothing.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let workspace = workspace.canonicalize().expect("workspace root");
        let temp = std::env::temp_dir().canonicalize().expect("temp dir");
        assert!(
            !temp.starts_with(&workspace),
            "the temp dir is inside the checkout; set TMPDIR elsewhere so no backup lands in the repo"
        );
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = format!("tidy-device-real-{}-{nanos}", std::process::id());
        Self::create_in(&temp, &name, &workspace).expect("a new private scratch dir")
    }

    /// Makes `parent/name` as a new 0700 directory. `mkdir` fails when the name exists, also as a symlink,
    /// so the directory is this run's alone. Only then is its real path checked against `workspace`.
    fn create_in(parent: &Path, name: &str, workspace: &Path) -> io::Result<Self> {
        let path = parent.join(name);
        DirBuilder::new().mode(0o700).create(&path)?;
        let mut made = Self(path);
        let real = made.0.canonicalize()?;
        if real.starts_with(workspace) {
            return Err(io::Error::other("the scratch dir is inside the checkout"));
        }
        made.0 = real;
        Ok(made)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A fresh, empty directory under the system temp dir for one scratch test.
fn test_base(tag: &str) -> Scratch {
    let temp = std::env::temp_dir().canonicalize().unwrap();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let name = format!("tidy-scratch-test-{tag}-{}-{nanos}", std::process::id());
    Scratch::create_in(&temp, &name, Path::new("/nonexistent-workspace")).unwrap()
}

#[test]
fn scratch_is_new_private_and_removed_on_drop() {
    let base = test_base("new");
    let dir = Scratch::create_in(&base.0, "s", Path::new("/nonexistent-workspace")).unwrap();
    let mode = std::fs::metadata(&dir.0).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    let path = dir.0.clone();
    drop(dir);
    assert!(!path.exists());
}

#[test]
fn scratch_refuses_a_name_that_already_exists() {
    let base = test_base("exists");
    // A symlink planted at the name, pointing into another directory (the checkout, in the real attack).
    let target = base.0.join("target");
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, base.0.join("link")).unwrap();
    assert!(Scratch::create_in(&base.0, "link", Path::new("/nonexistent-workspace")).is_err());
    std::fs::create_dir(base.0.join("plain")).unwrap();
    assert!(Scratch::create_in(&base.0, "plain", Path::new("/nonexistent-workspace")).is_err());
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
}

#[test]
fn scratch_inside_the_workspace_is_refused_and_removed() {
    let base = test_base("inside");
    // Pretend `base` is the checkout.
    assert!(Scratch::create_in(&base.0, "s", &base.0).is_err());
    assert!(!base.0.join("s").exists());
}

#[tokio::test]
#[ignore = "needs an unlocked, trusted iPhone on USB"]
async fn read_and_back_up_one_phone() {
    let phone = IdeviceDevice::open(None).await.expect("one phone on USB");
    println!("phone: {}", phone.info().udid);

    let dir = Scratch::new();
    let store = BackupStore::new(&dir.0);
    let (reply, path) = read_and_backup(&phone, &store, SystemTime::now())
        .await
        .expect("read and back up");
    let saved = std::fs::metadata(&path).expect("backup exists").len();
    assert_eq!(
        usize::try_from(saved).unwrap(),
        reply.bytes().len(),
        "backup holds the exact reply"
    );
    println!("state: {saved} bytes saved");

    let (editing, notes) =
        tidy_core::Session::read(&reply, Grid::default().into()).expect("decode");
    println!(
        "pages: {}, decode notes: {}",
        editing.layout().pages().len(),
        notes.len()
    );

    let inv = phone.read_inventory().await.expect("inventory");
    let apps = inv
        .reply()
        .value()
        .as_dictionary()
        .and_then(|d| d.get("LookupResult"))
        .and_then(|v| v.as_dictionary());
    println!(
        "inventory: {} entries",
        apps.map_or(0, plist::Dictionary::len)
    );

    let metrics = phone.read_metrics().await.expect("metrics");
    println!("metrics: {} bytes", metrics.bytes().len());

    match phone.wallpaper_png().await {
        Ok(Some(png)) => println!("wallpaper: {} bytes", png.len()),
        Ok(None) => println!("wallpaper: none"),
        Err(e) => println!("wallpaper: {e}"),
    }
}
