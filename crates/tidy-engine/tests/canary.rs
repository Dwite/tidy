//! G17 for tidy-engine: no `Debug` or `Display` text of a store, a store error, a lock or an
//! apply id shows the UDID, a store's root or an app id of a pin book.
//!
//! The oracle is a substring search over every value the stores give, formatted with `{:?}`,
//! `{:#?}` and, where there is one, `{}`. The table must hold exactly the entries [`COVERED`]
//! names, so a lost entry fails the test.
//!
//! The type registry (`tidy-core/tests/common/registry.rs`) reads tidy-engine's sources: every
//! public type must be the outermost type of a row here, or be in [`SAFE`] with the reason it
//! cannot print text of the phone. Raw variants are named in [`RAW_VARIANTS`], and every
//! crate-private type with `Debug` in [`INTERNAL_DEBUG`].
//!
//! The texts the stores keep (a journal, a pin book) must hold the real values: the last checks
//! read them back.

#[path = "../../tidy-core/tests/common/registry.rs"]
mod registry;

use std::collections::BTreeSet;
use std::fmt::{Debug, Display};
use std::path::PathBuf;

use tidy_core::{
    BackupId, Cell, ContentDigest, GridDigest, ItemId, Layout, Looks, PinBook, RawReply, Record,
    Session, Udid, WriteKind,
};
use tidy_engine::{ApplyId, FileStore, Journals, Locks, MemStore, PinLedger, StoreError};

/// Every canary holds this.
const MARK: &str = "qzk";

/// A UDID of the fake pattern (O§13) whose every 4 characters but `0000` are rare in other text.
const UDID: &str = "0000000c-0ffeec0ffeec0ffe";

/// The app the pin book pins.
const APP: &str = "qzk.engine.app";

/// Every entry of the table, by name. Each must be there, and nothing else.
const COVERED: &[&str] = &[
    "BadApplyId",
    "FileStore",
    "MemStore",
    "StoreError BadKey",
    "StoreError Exists",
    "StoreError Io",
    "StoreError Journal",
    "StoreError MissingKey",
    "StoreError Pins",
    "StoreError RootChanged",
    "WriteLock file",
    "WriteLock memory",
];

/// Public types of tidy-engine that no row formats, and why none can print text of the phone.
const SAFE: &[(&str, &str)] = &[(
    "ApplyId",
    "an id the app makes for one apply; parse takes only [a-z0-9-], and no read gives one",
)];

/// Variants of public enums with a field of a raw type (`registry::RAW`).
const RAW_VARIANTS: &[(&str, &str)] = &[];

/// Crate-private types with `Debug`, and why it cannot print text of the phone.
const INTERNAL_DEBUG: &[(&str, &str)] = &[];

struct Row {
    what: String,
    ty: String,
    format: &'static str,
    text: String,
}

#[derive(Default)]
struct Shown(Vec<Row>);

impl Shown {
    fn add<T: Debug + ?Sized>(&mut self, what: &str, v: &T) {
        let ty = std::any::type_name::<T>();
        self.push(what, ty, "{:?}", format!("{v:?}"));
        self.push(what, ty, "{:#?}", format!("{v:#?}"));
    }

    fn add_display<T: Debug + Display + ?Sized>(&mut self, what: &str, v: &T) {
        self.add(what, v);
        self.push(what, std::any::type_name::<T>(), "{}", format!("{v}"));
    }

    fn push(&mut self, what: &str, ty: &str, format: &'static str, text: String) {
        self.0.push(Row {
            what: what.to_owned(),
            ty: registry::outer(ty),
            format,
            text,
        });
    }

    /// No text holds the mark, the UDID, any 4 characters of it but `0000`, or `root`, in either
    /// case.
    fn assert_clean(&self, root: &str) {
        let covered: BTreeSet<&str> = self.0.iter().map(|r| r.what.as_str()).collect();
        let expected: BTreeSet<&str> = COVERED.iter().copied().collect();
        assert_eq!(
            covered, expected,
            "the table must hold exactly the named entries"
        );
        let chars: Vec<char> = UDID.chars().collect();
        let mut secrets = vec![MARK.to_owned(), UDID.to_owned(), root.to_owned()];
        secrets.extend(
            chars
                .windows(4)
                .map(|w| w.iter().collect::<String>())
                .filter(|w| w != "0000"),
        );
        for Row {
            what, format, text, ..
        } in &self.0
        {
            for s in &secrets {
                let shown = text.to_ascii_lowercase().contains(&s.to_ascii_lowercase());
                assert!(!shown, "{what} {format} shows {s:?}: {text}");
            }
        }
    }

    /// Every public type of tidy-engine is formatted here or named in [`SAFE`].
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

fn hex_of(s: &str) -> String {
    s.bytes().fold(String::new(), |mut out, b| {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// A layout with [`APP`] pinned to cell 9 of its first page.
fn pinned() -> Layout {
    let mut app = plist::Dictionary::new();
    app.insert("bundleIdentifier".to_owned(), APP.into());
    app.insert("displayIdentifier".to_owned(), APP.into());
    let doc = plist::Value::Array(vec![
        plist::Value::Array(Vec::new()),
        plist::Value::Array(vec![plist::Value::Dictionary(app)]),
    ]);
    let mut bytes = Vec::new();
    doc.to_writer_binary(&mut bytes).expect("binary plist");
    let reply = RawReply::parse(bytes.into()).expect("a reply");
    let (s, _) = Session::read(&reply, std::sync::Arc::default(), &Looks::new()).expect("decodes");
    let id = ItemId::Display(tidy_core::DisplayId::parse(APP).expect("an id"));
    s.layout()
        .pin(&id, Cell::new(9).expect("a cell"))
        .expect("pins")
}

fn intent() -> Record {
    Record::Intent {
        kind: WriteKind::Apply,
        backup: BackupId::parse("icon-state-000000000001000.plist").expect("a backup id"),
        payload: [3; 32],
        before: ContentDigest::from_hex(&"01".repeat(32)).expect("hex"),
        target: ContentDigest::from_hex(&"02".repeat(32)).expect("hex"),
        grid: GridDigest::from_hex(&"05".repeat(32)).expect("hex"),
        pins_only: false,
        limits: vec![tidy_core::Unverifiable::HiddenPages],
        settle: tidy_core::ApplyConfig::default().settle_policy(),
    }
}

#[test]
fn no_text_of_tidy_engine_shows_the_phone() {
    let udid = Udid::parse(UDID).expect("a UDID");
    let apply = ApplyId::parse("apply-1").expect("an apply id");
    let root: PathBuf =
        std::env::temp_dir().join(format!("tidy-engine-canary-{}-{UDID}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mut book = PinBook::new(udid.clone());
    let layout = pinned();
    book.settle(&layout, true);
    assert!(book.settled(&layout));
    let mut shown = Shown::default();

    let mem = MemStore::new();
    let files = FileStore::new(&root).unwrap();
    for (name, lock_name, store) in [
        ("MemStore", "WriteLock memory", &mem as &dyn Stores),
        ("FileStore", "WriteLock file", &files as &dyn Stores),
    ] {
        let lock = store
            .try_lock(&udid)
            .expect("the lock opens")
            .expect("free");
        shown.add(lock_name, &lock);
        store.begin(&udid, &apply, &intent()).expect("begins");
        store.save(&book).expect("saves");
        assert_eq!(store.load(&udid).expect("loads"), book);
        assert_eq!(store.records(&udid, &apply).expect("reads"), vec![intent()]);
        store.debug(&mut shown, name);
        shown.add_display(
            "StoreError Exists",
            &store
                .begin(&udid, &apply, &intent())
                .expect_err("one journal per apply"),
        );
    }
    // What the stores keep holds the real values.
    let text = mem.pins_text(&udid).expect("a pin book");
    assert!(text.contains(UDID) && text.contains(&hex_of(APP)), "{text}");

    mem.set_pins_text(&udid, "qzk not a pin book\n");
    shown.add_display("StoreError Pins", &mem.load(&udid).expect_err("corrupt"));
    shown.add_display(
        "StoreError Journal",
        &StoreError::from(tidy_core::JournalError::Corrupt(1)),
    );
    shown.add_display(
        "StoreError Io",
        &StoreError::from(std::io::Error::other(format!("qzk {UDID}"))),
    );
    let key = root.join("device-key");
    std::fs::write(&key, b"qzk").expect("damages the key");
    shown.add_display(
        "StoreError BadKey",
        &files.load(&udid).expect_err("a damaged key"),
    );
    std::fs::remove_file(&key).expect("removes the key");
    shown.add_display(
        "StoreError MissingKey",
        &files.load(&udid).expect_err("no key"),
    );
    std::fs::remove_dir_all(&root).expect("removes the root");
    shown.add_display(
        "StoreError RootChanged",
        &files.load(&udid).expect_err("root removed"),
    );
    shown.add_display(
        "BadApplyId",
        &ApplyId::parse("qzk/apply").expect_err("not an apply id"),
    );

    shown.assert_clean(root.to_str().expect("a UTF-8 path"));
    shown.assert_every_type_checked();
}

/// Both stores, as the test drives them.
trait Stores: Locks + Journals + PinLedger {
    fn debug(&self, shown: &mut Shown, name: &str);
}

impl Stores for MemStore {
    fn debug(&self, shown: &mut Shown, name: &str) {
        shown.add(name, self);
    }
}

impl Stores for FileStore {
    fn debug(&self, shown: &mut Shown, name: &str) {
        shown.add(name, self);
    }
}
