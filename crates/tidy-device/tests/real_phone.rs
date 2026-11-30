//! Read-only run against a phone on USB. Ignored by default: `cargo test -p tidy-device --test real_phone
//! -- --ignored --nocapture`.
//!
//! It reads the state, the inventory and the metrics, saves the state in a private temp directory outside
//! the checkout, and prints counts only. The directory is removed when the test ends, also on failure. It
//! never prints a UDID, a name, an app id or a folder name, and it writes nothing to the phone. Do not
//! paste a backup file anywhere.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use tidy_core::{Device, Grid};
use tidy_device::{BackupStore, IdeviceDevice, read_and_backup};

/// A scratch directory outside the checkout. Dropping it removes it, so a failed run leaves nothing.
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
        Self(temp.join(format!("tidy-device-real-{}-{nanos}", std::process::id())))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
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
