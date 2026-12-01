//! `Session` over a wire backed by `tidy-sim`: real framing, a model of the phone behind it, and the real
//! core decoder on what comes back.

mod common;

use std::sync::Arc;
#[cfg(unix)]
use std::time::UNIX_EPOCH;

use common::{SimConnector, info};
use tidy_core::{BundleId, Device, DeviceError, Grid};
use tidy_device::Session;
#[cfg(unix)]
use tidy_device::{BackupError, BackupStore, read_and_backup};
use tidy_sim::{LookupOptions, Quirks, SimDevice, fixture};

fn phone() -> (SimConnector, Session<SimConnector>) {
    let c = SimConnector::new(SimDevice::new(fixture::demo(), Quirks::ios27_2()));
    (c.clone(), Session::new(c, info()))
}

#[tokio::test]
async fn icon_state_matches_the_sim_and_core_decodes_it() {
    let (c, s) = phone();
    let want = c.sim().get_icon_state();
    let got = s.read_icon_state().await.unwrap();
    assert_eq!(got.bytes().as_ref(), want.as_slice());
    let (editing, _) =
        tidy_core::Session::read(&got, Arc::new(Grid::default()), s.looks()).unwrap();
    assert!(editing.layout().pages().len() >= 3);
}

#[tokio::test]
async fn inventory_lists_placeholders_and_offloaded_apps() {
    let (c, s) = phone();
    let inv = s.read_inventory().await.unwrap();
    let with = c.sim().lookup(&LookupOptions::for_write());
    let without = c.sim().lookup(&LookupOptions::without_placeholders());
    assert_eq!(inv.bytes().as_ref(), with.as_slice());
    assert!(
        with.len() > without.len(),
        "demo has a placeholder and an offloaded app"
    );
    let body = inv.reply().value().as_dictionary().unwrap()["LookupResult"]
        .as_dictionary()
        .unwrap();
    assert!(
        body.contains_key("app.tidy.demo.newgame"),
        "downloading app is listed"
    );
    assert!(
        body.contains_key("app.tidy.demo.sketchpad"),
        "offloaded app is listed"
    );
}

#[tokio::test]
async fn an_empty_phone_has_no_usable_inventory() {
    let mut state = fixture::demo();
    state.apps.clear();
    let c = SimConnector::new(SimDevice::new(state, Quirks::ios27_2()));
    let s = Session::new(c, info());
    assert!(matches!(
        s.read_inventory().await,
        Err(DeviceError::Inventory(_))
    ));
}

#[tokio::test]
async fn metrics_reply_has_the_grid() {
    let (_, s) = phone();
    let m = s.read_metrics().await.unwrap();
    let d = m.reply().value().as_dictionary().unwrap();
    assert_eq!(d["homeScreenIconColumns"].as_signed_integer(), Some(4));
    assert_eq!(d["homeScreenIconRows"].as_signed_integer(), Some(6));
}

/// The sim's metrics reply parses to the sim's grid, read from the phone, not the defaults.
#[tokio::test]
async fn read_grid_gives_the_sims_grid() {
    let (_, s) = phone();
    let g = s.read_grid().await.unwrap();
    assert_eq!(
        (
            g.cols,
            g.rows,
            g.dock_slots,
            g.folder_page_slots,
            g.max_pages
        ),
        (4, 6, 4, 9, tidy_core::DEVICE_MAX_PAGES)
    );
    assert!(matches!(g.source, tidy_core::GridSource::Metrics(_)));
}

#[tokio::test]
async fn icons_and_wallpaper() {
    let (c, s) = phone();
    let known = BundleId::parse("app.tidy.demo.sketchpad").unwrap();
    assert!(s.icon_png(&known).await.unwrap().is_some());
    let unknown = BundleId::parse("app.tidy.demo.nothing").unwrap();
    assert_eq!(s.icon_png(&unknown).await.unwrap(), None);
    assert!(s.wallpaper_png().await.unwrap().is_some());
    *c.png.lock().unwrap() = None;
    assert!(matches!(
        s.wallpaper_png().await,
        Err(DeviceError::DeviceSaid(_))
    ));
}

#[tokio::test]
async fn a_full_read_session_only_sends_read_commands() {
    let (c, s) = phone();
    s.identify().await.unwrap();
    s.read_icon_state().await.unwrap();
    s.read_inventory().await.unwrap();
    s.read_metrics().await.unwrap();
    s.icon_png(&BundleId::parse("app.tidy.demo.sketchpad").unwrap())
        .await
        .unwrap();
    s.wallpaper_png().await.unwrap();
    let mut seen = c.commands();
    seen.sort();
    seen.dedup();
    assert_eq!(
        seen,
        [
            "Lookup",
            "getHomeScreenIconMetrics",
            "getHomeScreenWallpaperPNGData",
            "getIconPNGData",
            "getIconState",
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn read_and_backup_saves_the_exact_reply() {
    let (c, s) = phone();
    let root = std::env::temp_dir().join(format!("tidy-device-sim-backup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store = BackupStore::new(&root);
    let (reply, path) = read_and_backup(&s, &store, UNIX_EPOCH).await.unwrap();
    assert_eq!(
        std::fs::read(path.as_path()).unwrap(),
        c.sim().get_icon_state()
    );
    assert_eq!(store.load(&path).unwrap(), reply);
    assert_eq!(store.list(&info().udid).unwrap(), vec![path]);
    std::fs::remove_dir_all(&root).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_swapped_phone_is_not_backed_up_under_the_old_udid() {
    let (c, s) = phone();
    c.sim().state_mut().udid = "00000001-0000000000000001".to_owned();
    let root = std::env::temp_dir().join(format!("tidy-device-sim-swap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let err = read_and_backup(&s, &BackupStore::new(&root), UNIX_EPOCH)
        .await
        .unwrap_err();
    assert!(matches!(err, BackupError::WrongPhone));
    assert!(!root.exists());
}
