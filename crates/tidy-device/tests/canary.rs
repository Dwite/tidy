//! G17 for tidy-device: no `Debug` or `Display` text of a session, a backup store, a backup path,
//! a backup error, an image or the phone's identity shows the UDID, the store's directory or the
//! image bytes.
//!
//! The oracle is a substring search over every value the session and the store give, formatted
//! with `{:?}`, `{:#?}` and, where there is one, `{}`. The table must hold exactly the entries
//! [`COVERED`] names, so a lost entry fails the test.
//!
//! The type registry (`tidy-core/tests/common/registry.rs`) reads tidy-device's sources: every
//! public type must be the outermost type of a row here, or be in [`SAFE`] with the reason it
//! cannot print text of the phone. Raw variants are named in [`RAW_VARIANTS`], and every
//! crate-private type with `Debug` in [`INTERNAL_DEBUG`]: no test here can format those.

#![cfg(unix)]

mod common;
#[path = "../../tidy-core/tests/common/registry.rs"]
mod registry;

use std::collections::BTreeSet;
use std::fmt::{Debug, Display};
use std::time::UNIX_EPOCH;

use common::{SimConnector, tiny_png};
use tidy_core::{BundleId, Device, DeviceInfo, RawError, Transport, Udid};
use tidy_device::{BackupError, BackupPath, BackupStore, Session, read_and_backup};
use tidy_sim::{Quirks, SimDevice, fixture};

/// A UDID of the fake pattern (O§13) whose every 4 characters but `0000` are rare in other text.
const UDID: &str = "0000000c-0ffeec0ffeec0ffe";

/// Every entry of the table, by name. Each must be there, and nothing else.
const COVERED: &[&str] = &[
    "BackupError Io",
    "BackupError Unreadable",
    "BackupError WrongPhone",
    "BackupPath list",
    "BackupPath save",
    "BackupPath user",
    "BackupStore",
    "DeviceInfo",
    "PngBytes icon",
    "PngBytes wallpaper",
    "Session",
    "Udid identify",
    "read_and_backup",
];

/// Public types of tidy-device that no row formats, and why none can print text of the phone.
const SAFE: &[(&str, &str)] = &[
    (
        "Command",
        "fixed words and a BundleId, which prints its length only",
    ),
    ("Limits", "numbers and durations"),
    ("Service", "fixed words"),
    (
        "UsbConnector",
        "needs a usbmuxd to make; Debug prints only its Udid, which prints its length only",
    ),
    ("UsbWire", "no Debug and no Display"),
];

/// Variants of public enums with a field of a raw type (`registry::RAW`), and the table entry that
/// formats one or why none can print text of the phone.
const RAW_VARIANTS: &[(&str, &str)] = &[];

/// Crate-private types with `Debug`, and why it cannot print text of the phone. No test outside
/// the crate can format one, so each is named here. The lockdown request has no `Debug`: it holds
/// the host id and system BUID of the pair record (review round 4).
const INTERNAL_DEBUG: &[(&str, &str)] = &[
    (
        "MuxAddr",
        "the usbmuxd socket path or address of this host, not of the phone",
    ),
    (
        "MuxDevice",
        "a usbmuxd number, a flag and a Udid, which prints its length only",
    ),
    (
        "MuxRequest",
        "fixed words, numbers and a Udid, which prints its length only",
    ),
];

/// One formatted value: its table name, its outermost type, the format, the text, and the text
/// it must not hold besides the UDID and the store's root.
struct Row {
    what: String,
    ty: String,
    format: &'static str,
    text: String,
    secrets: Vec<String>,
}

/// Everything the test formatted.
#[derive(Default)]
struct Shown(Vec<Row>);

impl Shown {
    fn add<T: Debug + ?Sized>(&mut self, what: &str, v: &T) {
        self.add_hiding(what, v, &[]);
    }

    fn add_display<T: Debug + Display + ?Sized>(&mut self, what: &str, v: &T) {
        self.add(what, v);
        self.push(what, std::any::type_name::<T>(), "{}", format!("{v}"), &[]);
    }

    /// As [`Shown::add`], and no text holds any of `secrets`.
    fn add_hiding<T: Debug + ?Sized>(&mut self, what: &str, v: &T, secrets: &[String]) {
        let ty = std::any::type_name::<T>();
        self.push(what, ty, "{:?}", format!("{v:?}"), secrets);
        self.push(what, ty, "{:#?}", format!("{v:#?}"), secrets);
    }

    fn push(
        &mut self,
        what: &str,
        ty: &str,
        format: &'static str,
        text: String,
        secrets: &[String],
    ) {
        self.0.push(Row {
            what: what.to_owned(),
            ty: registry::outer(ty),
            format,
            text,
            secrets: secrets.to_vec(),
        });
    }

    /// No text holds the UDID, any 4 characters of it but `0000`, `root` or a row's own secrets,
    /// in either case.
    fn assert_clean(&self, root: &str) {
        let covered: BTreeSet<&str> = self.0.iter().map(|r| r.what.as_str()).collect();
        let expected: BTreeSet<&str> = COVERED.iter().copied().collect();
        assert_eq!(
            covered, expected,
            "the table must hold exactly the named entries"
        );
        let chars: Vec<char> = UDID.chars().collect();
        let mut common = vec![UDID.to_owned(), root.to_owned()];
        common.extend(
            chars
                .windows(4)
                .map(|w| w.iter().collect::<String>())
                .filter(|w| w != "0000"),
        );
        for Row {
            what,
            format,
            text,
            secrets,
            ..
        } in &self.0
        {
            for s in common.iter().chain(secrets) {
                let shown = text.to_ascii_lowercase().contains(&s.to_ascii_lowercase());
                assert!(!shown, "{what} {format} shows {s:?}: {text}");
            }
        }
    }

    /// Every public type of tidy-device is formatted here or named in [`SAFE`].
    fn assert_every_type_checked(&self) {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let api = registry::scan(&src, &[]);
        let rows: Vec<(String, &'static str)> =
            self.0.iter().map(|r| (r.ty.clone(), r.format)).collect();
        registry::check(&api, &rows, SAFE, &[]);
        registry::check_raw_variants(&api, RAW_VARIANTS);
        registry::check_internal_debug(&api, INTERNAL_DEBUG);
    }
}

fn info() -> DeviceInfo {
    DeviceInfo {
        udid: Udid::parse(UDID).unwrap(),
        transport: Transport::Usb,
    }
}

/// A PNG that carries the UDID as text, as a `tEXt` chunk might.
fn png_with_udid() -> Vec<u8> {
    let mut png = tiny_png();
    png.extend_from_slice(UDID.as_bytes());
    png
}

/// Texts of the image bytes: the signature as `Bytes` and `Vec<u8>` print it.
fn png_secrets() -> Vec<String> {
    vec!["\\x89PNG".to_owned(), "137, 80, 78, 71".to_owned()]
}

#[tokio::test]
async fn no_text_of_tidy_device_shows_the_phone() {
    let c = SimConnector::new(SimDevice::new(fixture::demo(), Quirks::ios27_2()));
    c.sim().state_mut().udid = UDID.to_owned();
    *c.png.lock().unwrap() = Some(png_with_udid());
    let phone = Session::new(c.clone(), info());
    let root =
        std::env::temp_dir().join(format!("tidy-device-canary-{}-{UDID}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store = BackupStore::new(&root);
    let mut shown = Shown::default();

    shown.add("Session", &phone);
    shown.add("BackupStore", &store);
    shown.add("DeviceInfo", phone.info());
    shown.add_display("Udid identify", &phone.identify().await.unwrap());

    let icon = phone
        .icon_png(&BundleId::parse("app.tidy.demo.sketchpad").unwrap())
        .await
        .unwrap();
    let wallpaper = phone.wallpaper_png().await.unwrap();
    for png in [&icon, &wallpaper] {
        let png = png.as_ref().expect("the sim has an image");
        assert_eq!(png.bytes().as_ref(), png_with_udid().as_slice());
    }
    shown.add_hiding("PngBytes icon", &icon, &png_secrets());
    shown.add_hiding("PngBytes wallpaper", &wallpaper, &png_secrets());

    let read = read_and_backup(&phone, &store, UNIX_EPOCH).await.unwrap();
    shown.add("read_and_backup", &read);
    let (reply, path) = read;
    assert!(path.as_path().to_str().unwrap().contains(UDID));
    shown.add_display("BackupPath save", &path);
    let listed = store.list(&info().udid).unwrap();
    assert_eq!(listed, vec![path.clone()]);
    shown.add("BackupPath list", &listed);
    assert_eq!(store.load(&path).unwrap(), reply);

    // A backup the user exported under a name that holds the UDID, then one that is not a plist.
    let exported = root.join(format!("export-{UDID}.plist"));
    std::fs::rename(path.as_path(), &exported).unwrap();
    let picked = BackupPath::from_user_path(&exported);
    shown.add_display("BackupPath user", &picked);
    assert_eq!(store.load(&picked).unwrap(), reply);
    std::fs::write(&exported, format!("bplist00{UDID}")).unwrap();
    let unreadable = store.load(&picked).expect_err("not a plist");
    let BackupError::Unreadable(RawError::Plist(detail)) = &unreadable else {
        panic!("{unreadable:?}")
    };
    assert_ne!(detail.reveal(), "");
    shown.add_hiding(
        "BackupError Unreadable",
        &unreadable,
        &[detail.reveal().to_owned()],
    );
    shown.push(
        "BackupError Unreadable",
        std::any::type_name::<BackupError>(),
        "{}",
        unreadable.to_string(),
        &[detail.reveal().to_owned()],
    );

    std::fs::remove_file(&exported).unwrap();
    shown.add_display(
        "BackupError Io",
        &store.load(&picked).expect_err("the file is gone"),
    );
    c.sim().state_mut().udid = "00000001-0000000000000001".to_owned();
    shown.add_display(
        "BackupError WrongPhone",
        &read_and_backup(&phone, &store, UNIX_EPOCH)
            .await
            .expect_err("another phone"),
    );

    shown.assert_clean(root.to_str().unwrap());
    shown.assert_every_type_checked();
    std::fs::remove_dir_all(&root).unwrap();
}
