//! Read-only run against a phone on USB. Ignored by default: `cargo test -p tidy-device --test real_phone
//! -- --ignored --nocapture`.
//!
//! It reads the state, the inventory and the metrics, saves the state in a private temp directory, and
//! prints counts only. It never prints a UDID, a name, an app id or a folder name, and it writes nothing
//! to the phone. Do not paste a backup file anywhere.

use std::time::SystemTime;

use tidy_core::{Device, Grid, KeyAlloc, decode};
use tidy_device::{BackupStore, IdeviceDevice, read_and_backup};

#[tokio::test]
#[ignore = "needs an unlocked, trusted iPhone on USB"]
async fn read_and_back_up_one_phone() {
    let phone = IdeviceDevice::open(None).await.expect("one phone on USB");
    println!("phone: {}", phone.info().udid);

    let dir = tempdir();
    let store = BackupStore::new(&dir);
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

    let (layout, notes) =
        decode(&reply, Grid::default().into(), None, &mut KeyAlloc::new()).expect("decode");
    println!(
        "pages: {}, decode notes: {}",
        layout.pages().len(),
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
    std::fs::remove_dir_all(&dir).ok();
}

fn tempdir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("tidy-device-real-{}", std::process::id()))
}
