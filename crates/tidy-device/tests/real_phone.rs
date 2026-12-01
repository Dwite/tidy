//! Read-only runs against a phone on USB. The phone tests are ignored by default; the scratch tests always
//! run. `cargo test -p tidy-device --test real_phone -- --ignored --nocapture`.
//!
//! `probe_the_write_path_without_writing` runs the core pipeline on a real read, offline: parse, decode,
//! metrics grid, validate, build the payload (never sent), compare the read with itself, and a second read
//! 10 s later. It prints counts, shapes and plist key names only, keeps no file and writes nothing to the
//! phone: every call is a read of the `Command` set (`read_only_guard`).
//!
//! It reads the state, the inventory and the metrics, saves the state in a private temp directory outside
//! the checkout, and prints counts only. The directory is removed when the test ends, also on failure. It
//! never prints a UDID, a name, an app id or a folder name, and it writes nothing to the phone. Do not
//! paste a backup file anywhere.
#![cfg(unix)]

mod common;

use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use std::collections::BTreeMap;
use std::time::Duration;

use plist::Value;
use tidy_core::{
    Device, DockTile, Grid, HelperList, PageUuid, ReadbackPolicy, Session, Source, Tile, Verdict,
    WireFlags, WriteContext, WriteFacts, build_payload, decode_inventory, validate,
};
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
    println!("phone: found");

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
        tidy_core::Session::read(&reply, Grid::default().into(), phone.looks()).expect("decode");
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

/// A key name fit to print: plain ASCII letters, as SpringBoard's own keys are. Anything else (a bundle
/// id used as a key, say) prints as `<other>`.
fn key_name(k: &str) -> &str {
    if !k.is_empty() && k.len() <= 64 && k.bytes().all(|b| b.is_ascii_alphabetic()) {
        k
    } else {
        "<other>"
    }
}

/// The names of the dictionary keys whose values differ between `a` and `b`, at any depth, and how often;
/// `<len>` counts arrays whose length differs, `<type>` values of another type. Arrays compare by position.
fn differing_keys(a: &Value, b: &Value, at: &str, out: &mut BTreeMap<String, usize>) {
    match (a, b) {
        (Value::Dictionary(x), Value::Dictionary(y)) => {
            for k in x
                .keys()
                .chain(y.keys().filter(|k| !x.contains_key(k.as_str())))
            {
                match (x.get(k), y.get(k)) {
                    (Some(va), Some(vb)) => differing_keys(va, vb, key_name(k), out),
                    _ => {
                        *out.entry(format!("{}(added or removed)", key_name(k)))
                            .or_default() += 1;
                    }
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                *out.entry(format!("{at}<len>")).or_default() += 1;
            }
            for (va, vb) in x.iter().zip(y) {
                differing_keys(va, vb, at, out);
            }
        }
        _ if std::mem::discriminant(a) != std::mem::discriminant(b) => {
            *out.entry(format!("{at}<type>")).or_default() += 1;
        }
        _ if a != b => *out.entry(at.to_owned()).or_default() += 1,
        _ => {}
    }
}

/// A variant name of a `Debug` text: the part before the first `(`, `{` or space. Ids never print (G17).
fn kind(debug: &str) -> &str {
    debug.split(['(', '{', ' ']).next().unwrap_or("")
}

#[tokio::test]
#[ignore = "needs an unlocked, trusted iPhone on USB"]
async fn probe_the_write_path_without_writing() {
    let phone = IdeviceDevice::open(None).await.expect("one phone on USB");
    println!("phone: found");
    probe(&phone, Duration::from_secs(10)).await;
}

/// The probe on the fake SpringBoard: it runs on every test run, so the phone run meets no new bug.
#[tokio::test]
async fn the_probe_runs_on_the_sim() {
    let sim = tidy_sim::SimDevice::new(tidy_sim::fixture::demo(), tidy_sim::Quirks::ios27_2());
    let phone = tidy_device::Session::new(common::SimConnector::new(sim), common::info());
    probe(&phone, Duration::ZERO).await;
}

/// Read, parse, decode, validate, build (never sent), compare the read with itself (a `Match`), and
/// read again after `wait`.
async fn probe(phone: &impl Device, wait: Duration) {
    let grid = std::sync::Arc::new(probe_grid(phone).await);

    let raw_inv = phone.read_inventory().await.expect("inventory");
    let inv = decode_inventory(&raw_inv, &HelperList::default()).expect("inventory decodes");
    println!("inventory: {} apps", inv.len());

    // The icon state last: `compare_readback` takes only the phone's last answer.
    let reply = phone.read_icon_state().await.expect("icon state");
    println!("state: {} bytes", reply.bytes().len());
    let (mut session, notes) = Session::read(&reply, grid.clone(), phone.looks()).expect("decode");
    let layout = session.layout().clone();
    print_shape(&layout, &notes);

    let ignored = check_and_build(&layout, &session, &phone.info().udid, &inv, &grid);

    let bundle = |s: &str| tidy_core::BundleId::parse(s).expect("an id");
    let facts = WriteFacts::new(
        ignored.iter().map(|d| bundle(d.as_str())),
        inv.home_eligible(true).map(|a| a.bundle.clone()),
    );
    let verdict = session
        .compare_readback(
            &reply,
            grid.clone(),
            &reply,
            &facts,
            &ReadbackPolicy::strict(),
        )
        .expect("a verdict");
    let verdict_kind = match &verdict {
        Verdict::Match { tolerated, .. } => format!("Match, {} tolerances", tolerated.len()),
        Verdict::Unchanged => "Unchanged".to_owned(),
        Verdict::Inconclusive { .. } => "Inconclusive".to_owned(),
        Verdict::Mismatch(m) => format!("Mismatch at {} sites", m.len()),
    };
    println!("the read compared with itself: {verdict_kind}");
    assert!(
        matches!(verdict, Verdict::Match { .. }),
        "the read compared with itself is {verdict_kind}"
    );

    std::thread::sleep(wait);
    let again = phone.read_icon_state().await.expect("second icon state");
    let mut differ = BTreeMap::new();
    differing_keys(reply.value(), again.value(), "<top>", &mut differ);
    println!(
        "second read {} s later: {} bytes, same bytes: {}, differing keys: {differ:?}",
        wait.as_secs(),
        again.bytes().len(),
        again.bytes() == reply.bytes()
    );
}

/// The metrics keys, and the grid they give. On a refusal the probe goes on with the defaults: it
/// writes nothing, so no write takes them.
async fn probe_grid(phone: &impl Device) -> Grid {
    let metrics = phone.read_metrics().await.expect("metrics");
    let mut keys: Vec<&str> = metrics
        .reply()
        .value()
        .as_dictionary()
        .map(|d| d.keys().map(|k| key_name(k)).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    println!("metrics keys: {keys:?}");
    match Grid::from_metrics(&metrics) {
        Ok(g) => {
            println!(
                "metrics grid: {} x {}, dock {}, folder page {}, pages {}",
                g.cols, g.rows, g.dock_slots, g.folder_page_slots, g.max_pages
            );
            g
        }
        Err(e) => {
            println!("metrics refused: {e}; the probe goes on with the defaults (no write)");
            Grid::default()
        }
    }
}

fn print_shape(layout: &tidy_core::Layout, notes: &[tidy_core::DecodeNote]) {
    let folders = layout
        .pages()
        .iter()
        .flat_map(|p| p.tiles())
        .filter(|t| matches!(t, Tile::Folder(_)))
        .count()
        + layout
            .dock()
            .iter()
            .filter(|t| matches!(t, DockTile::Folder(_)))
            .count();
    println!(
        "layout: {} pages, dock {}, {} folders, {} locked pages, view-only: {}, decode notes: {}",
        layout.pages().len(),
        layout.dock().len(),
        folders,
        layout.pages().iter().filter(|p| p.lock().is_some()).count(),
        layout.read_only().is_some(),
        notes.len()
    );
    let mut note_kinds = BTreeMap::<String, usize>::new();
    for n in notes {
        *note_kinds
            .entry(kind(&format!("{n:?}")).to_owned())
            .or_default() += 1;
    }
    println!("decode note kinds: {note_kinds:?}");
}

/// Validate the read as its own target and build the payload, never sent. Returns the `ignored` list.
fn check_and_build(
    layout: &tidy_core::Layout,
    session: &Session,
    udid: &tidy_core::Udid,
    inv: &tidy_core::Inventory,
    grid: &Grid,
) -> Vec<tidy_core::DisplayId> {
    let flags = WireFlags::default();
    let checked = validate(
        layout,
        &WriteContext {
            source: Source::of(udid, session),
            inventory: inv,
            grid,
            flags: &flags,
        },
    );
    match checked {
        Ok(v) => {
            let mut warnings = BTreeMap::<String, usize>::new();
            for w in v.warnings() {
                *warnings
                    .entry(kind(&format!("{w:?}")).to_owned())
                    .or_default() += 1;
            }
            println!("validate: passed, warnings {warnings:?}");
            let mut n = 0u64;
            let mut fake_id = || {
                n += 1;
                PageUuid::parse(&format!("0000AAAA-0000-4000-8000-{n:012X}")).expect("a UUID")
            };
            match build_payload(&v, inv, &mut fake_id) {
                Ok(p) => {
                    println!(
                        "payload (built, never sent): {} bytes framed, {} ignored",
                        p.framed().len(),
                        p.ignored().len()
                    );
                    p.ignored().to_vec()
                }
                Err(e) => {
                    println!("payload refused: {e}");
                    Vec::new()
                }
            }
        }
        Err(r) => {
            let mut kinds = BTreeMap::<String, usize>::new();
            for x in r.violations() {
                *kinds.entry(kind(&format!("{x:?}")).to_owned()).or_default() += 1;
            }
            println!("validate: refused, violation kinds {kinds:?}");
            Vec::new()
        }
    }
}

#[test]
fn the_probe_prints_plain_key_names_only() {
    assert_eq!(key_name("iconModDate"), "iconModDate");
    assert_eq!(key_name("com.example.secret"), "<other>");
    assert_eq!(key_name(""), "<other>");
    let a = Value::Array(vec![Value::Dictionary(
        [
            ("iconModDate".to_owned(), Value::Integer(1.into())),
            ("com.example.secret".to_owned(), Value::Integer(1.into())),
        ]
        .into_iter()
        .collect(),
    )]);
    let b = Value::Array(vec![Value::Dictionary(
        [
            ("iconModDate".to_owned(), Value::Integer(2.into())),
            ("com.example.secret".to_owned(), Value::Integer(2.into())),
        ]
        .into_iter()
        .collect(),
    )]);
    let mut out = BTreeMap::new();
    differing_keys(&a, &b, "<top>", &mut out);
    assert_eq!(
        out,
        BTreeMap::from([("<other>".to_owned(), 1), ("iconModDate".to_owned(), 1)])
    );
    assert_eq!(kind("HelperPlaced(DisplayId(<5 bytes>))"), "HelperPlaced");
}
