//! G17 for the backup store: no `Debug` or `Display` text of a backup path, a backup error or
//! the phone's identity shows the UDID or the store's directory.
//!
//! The oracle is a substring search over every value the store and a backed-up read give,
//! formatted with `{:?}`, `{:#?}` and, where there is one, `{}`. The table must hold exactly
//! the entries [`COVERED`] names, so a lost entry fails the test.

#![cfg(unix)]

mod common;

use std::collections::BTreeSet;
use std::fmt::{Debug, Display};
use std::time::UNIX_EPOCH;

use common::SimConnector;
use tidy_core::{Device, DeviceInfo, Transport, Udid};
use tidy_device::{BackupStore, Session, read_and_backup};
use tidy_sim::{Quirks, SimDevice, fixture};

/// A UDID of the fake pattern (O§13) whose every 4 characters but `0000` are rare in other text.
const UDID: &str = "0000000c-0ffeec0ffeec0ffe";

/// Every entry of the table, by name. Each must be there, and nothing else.
const COVERED: &[&str] = &[
    "BackupError Io",
    "BackupError WrongPhone",
    "BackupPath list",
    "BackupPath save",
    "DeviceInfo",
    "Udid identify",
    "read_and_backup",
];

/// Everything the test formatted: the table name, the format and the text.
#[derive(Default)]
struct Shown(Vec<(String, &'static str, String)>);

impl Shown {
    fn add(&mut self, what: &str, v: &impl Debug) {
        self.0.push((what.to_owned(), "{:?}", format!("{v:?}")));
        self.0.push((what.to_owned(), "{:#?}", format!("{v:#?}")));
    }

    fn add_display(&mut self, what: &str, v: &(impl Debug + Display)) {
        self.add(what, v);
        self.0.push((what.to_owned(), "{}", format!("{v}")));
    }

    /// No text holds the UDID, any 4 characters of it but `0000`, or `root`.
    fn assert_clean(&self, root: &str) {
        let covered: BTreeSet<&str> = self.0.iter().map(|(w, _, _)| w.as_str()).collect();
        let expected: BTreeSet<&str> = COVERED.iter().copied().collect();
        assert_eq!(
            covered, expected,
            "the table must hold exactly the named entries"
        );
        let chars: Vec<char> = UDID.chars().collect();
        let mut secrets = vec![UDID.to_owned(), root.to_owned()];
        secrets.extend(
            chars
                .windows(4)
                .map(|w| w.iter().collect::<String>())
                .filter(|w| w != "0000"),
        );
        for (what, format, text) in &self.0 {
            for s in &secrets {
                let shown = text.to_ascii_lowercase().contains(&s.to_ascii_lowercase());
                assert!(!shown, "{what} {format} shows {s:?}: {text}");
            }
        }
    }
}

fn info() -> DeviceInfo {
    DeviceInfo {
        udid: Udid::parse(UDID).unwrap(),
        transport: Transport::Usb,
    }
}

#[tokio::test]
async fn no_text_of_the_backup_store_shows_the_udid() {
    let c = SimConnector::new(SimDevice::new(fixture::demo(), Quirks::ios27_2()));
    c.sim().state_mut().udid = UDID.to_owned();
    let phone = Session::new(c.clone(), info());
    let root = std::env::temp_dir().join(format!("tidy-device-canary-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store = BackupStore::new(&root);
    let mut shown = Shown::default();

    shown.add("DeviceInfo", phone.info());
    shown.add_display("Udid identify", &phone.identify().await.unwrap());
    let read = read_and_backup(&phone, &store, UNIX_EPOCH).await.unwrap();
    shown.add("read_and_backup", &read);
    let (reply, path) = read;
    assert!(path.as_path().to_str().unwrap().contains(UDID));
    shown.add_display("BackupPath save", &path);
    let listed = store.list(&info().udid).unwrap();
    assert_eq!(listed, vec![path.clone()]);
    shown.add("BackupPath list", &listed);
    assert_eq!(store.load(&path).unwrap(), reply);

    std::fs::remove_file(path.as_path()).unwrap();
    shown.add_display(
        "BackupError Io",
        &store.load(&path).expect_err("the file is gone"),
    );
    c.sim().state_mut().udid = "00000001-0000000000000001".to_owned();
    shown.add_display(
        "BackupError WrongPhone",
        &read_and_backup(&phone, &store, UNIX_EPOCH)
            .await
            .expect_err("another phone"),
    );

    shown.assert_clean(root.to_str().unwrap());
    std::fs::remove_dir_all(&root).unwrap();
}
