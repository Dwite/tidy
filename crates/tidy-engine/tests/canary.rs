//! G17 for tidy-engine: no `Debug` or `Display` text of a store, a store error, a lock, an apply
//! id, a runner's report, a Restore offer, a recovery or a send error shows the UDID, a store's
//! root, an app id of a pin book or a folder name of the phone.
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

mod common;
#[path = "../../tidy-core/tests/common/registry.rs"]
mod registry;

use std::collections::BTreeSet;
use std::fmt::{Debug, Display};
use std::path::PathBuf;

use common::{Bench, SimPhone, edit_move, session, widgets_alone};
use tidy_core::{
    BackupId, Cell, ContentDigest, GridDigest, ItemId, Layout, Looks, PinBook, RawReply, Record,
    Session, Udid, WriteKind,
};
use tidy_core::{Backups, Detail, DeviceError, Outcome};
use tidy_engine::{
    ApplyId, FileStore, Journals, Locks, MemBackups, MemStore, PinLedger, RecoverError, SendError,
    StoreError,
};
use tidy_sim::{Quirks, SimDevice};

/// Every canary holds this.
const MARK: &str = "qzk";

/// A UDID of the fake pattern (O§13) whose every 4 characters but `0000` are rare in other text.
const UDID: &str = "0000000c-0ffeec0ffeec0ffe";

/// The app the pin book pins.
const APP: &str = "qzk.engine.app";

/// Every entry of the table, by name. Each must be there, and nothing else.
const COVERED: &[&str] = &[
    "Approval",
    "BadApplyId",
    "MemBackups",
    "NoBackup",
    "RecoverError Config",
    "RecoverError LockBusy",
    "RecoverError OfferClosed",
    "RecoverError Store",
    "Recovered",
    "Report changed",
    "Report restored",
    "RestoreOffer",
    "SendError NotSent",
    "SendError Uncertain",
    "Stopped",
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
const SAFE: &[(&str, &str)] = &[
    ("ApplyRequest", "no Debug and no Display"),
    ("Host", "no Debug and no Display"),
    ("RestoreRequest", "no Debug and no Display"),
    ("Stores", "no Debug and no Display"),
];

/// Variants of public enums with a field of a raw type (`registry::RAW`).
const RAW_VARIANTS: &[(&str, &str)] = &[];

/// Crate-private types with `Debug`, and why it cannot print text of the phone.
const INTERNAL_DEBUG: &[(&str, &str)] = &[(
    "DraftDigest",
    "prints 16 hex digits of a SHA-256 over the draft's canonical form and pins",
)];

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
        source: None,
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

/// The folder name of the phone, and the one a person gives it while a write runs.
const FOLDER: &str = "qzkFolderName";
const RENAMED: &str = "qzkRenamedByHand";

/// The Demo phone with the canary UDID and a canary folder name.
fn canary_phone() -> SimPhone {
    let mut state = widgets_alone(tidy_sim::fixture::demo());
    UDID.clone_into(&mut state.udid);
    rename_folder(&mut state.pages, FOLDER);
    SimPhone::new(state, Quirks::ios27_2())
}

fn rename_folder(pages: &mut [tidy_sim::Page], name: &str) {
    let folder = pages
        .iter_mut()
        .flat_map(|p| p.slots.iter_mut())
        .find(|s| s.icon.is_folder())
        .expect("the Demo has a folder");
    folder.icon.raw.insert("displayName".into(), name.into());
}

/// The runner on the canary phone: a write a person's rename turns into `RecoveryRequired`, the
/// Restore they approve, a crash and its recovery, and the errors on the way.
async fn runner_values(shown: &mut Shown) {
    let p = canary_phone();
    let b = Bench::new();
    let mut s = session(&p).await;
    assert!(edit_move(&mut s, 0, 2, 0), "the edit applies");
    p.hooks().after_send.push((
        1,
        Box::new(|d: &mut SimDevice| rename_folder(&mut d.state_mut().pages, RENAMED)),
    ));
    shown.add("Approval", &tidy_engine::Approval::of(&p.udid(), &s));
    let mut r = b.run(&p, &mut s).await;
    assert!(matches!(r.outcome, Outcome::Failed(_)), "{:?}", r.outcome);
    assert!(
        !r.difference().is_empty(),
        "the difference names the folder"
    );
    shown.add("Report changed", &r);
    let offer = r.take_restore_offer().expect("a Restore is offered");
    shown.add("RestoreOffer", &offer);
    let r = b.restore(&p, offer).await;
    assert!(
        matches!(r.outcome, Outcome::Restored { .. }),
        "{:?}",
        r.outcome
    );
    shown.add("Report restored", &r);

    let mut s = session(&p).await;
    assert!(edit_move(&mut s, 0, 2, 0), "the edit applies");
    let stopped = b
        .run_with(&p, &mut s, common::config(), Some(9))
        .await
        .expect_err("stopped after the send");
    shown.add("Stopped", &stopped);
    for one in b.recover(&p).await {
        shown.add("Recovered", &one);
    }
    let held = b.store.try_lock(&p.udid()).expect("opens").expect("free");
    let busy = tidy_engine::recover(&p, &b.stores(), &p.udid(), &common::config())
        .await
        .expect_err("the lock is held");
    assert!(matches!(busy, RecoverError::LockBusy));
    shown.add_display("RecoverError LockBusy", &busy);
    drop(held);
    shown.add_display(
        "RecoverError Store",
        &RecoverError::from(StoreError::from(std::io::Error::other(format!(
            "qzk {UDID}"
        )))),
    );
    shown.add_display(
        "RecoverError Config",
        &RecoverError::Config(tidy_core::ConfigError::DeadlineTooLong),
    );
    shown.add_display("RecoverError OfferClosed", &RecoverError::OfferClosed);
    let said = || DeviceError::Transport(Detail::new(format!("qzkSendSaid {UDID}")));
    shown.add_display("SendError NotSent", &SendError::NotSent(said()));
    shown.add_display("SendError Uncertain", &SendError::Uncertain(said()));
    shown.add("MemBackups", &b.backups);
    let missing = tidy_core::BackupId::parse("qzk-missing").expect("a backup id");
    let none = Backups::load(&MemBackups::new(), &p.udid(), &missing).expect_err("no backup");
    shown.add_display("NoBackup", &none);
}

#[tokio::test(start_paused = true)]
async fn no_text_of_tidy_engine_shows_the_phone() {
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

    runner_values(&mut shown).await;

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
