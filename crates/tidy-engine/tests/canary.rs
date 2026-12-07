//! G17 for tidy-engine: no `Debug` or `Display` text of a store, a store error, a lock, an apply
//! id, a runner's report, a Restore offer, a recovery, a send error or a tool shows the UDID, a
//! store's root, an app id of a pin book or a folder name of the phone.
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
use std::sync::Arc;

use common::{Bench, SimPhone, edit_move, session, widgets_alone};
use tidy_core::{
    BackupId, Cell, ContentDigest, GridDigest, ItemId, Layout, Looks, PinBook, RawReply, Record,
    Session, Udid, WriteKind,
};
use tidy_core::{Backups, Detail, DeviceError, Outcome};
use tidy_engine::{
    ApplyId, FileStore, Journals, Locks, MemBackups, MemStore, ModelTools, PinLedger, RecoverError,
    SendError, StoreError,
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
    "ApplyError Expired",
    "ApplyError Tool",
    "Approval",
    "ApprovalQueue",
    "Grant",
    "HumanTools",
    "ModelTools",
    "ProposalId",
    "ProposalId given",
    "RequestId",
    "RequestId given",
    "RequestState approved",
    "RequestState done",
    "ToolError BadArgs",
    "ToolError Device",
    "ToolError Edit",
    "ToolError NotPending",
    "ToolError StaleBase",
    "ToolError UnknownTool",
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
    // Tool views: JSON for a model, with app ids and folder names in it as data (O§9).
    ("AnnotationContext", "no Debug and no Display"),
    ("BackupList", "no Debug and no Display"),
    ("BackupView", "no Debug and no Display"),
    ("EditOp", "no Debug and no Display"),
    ("GridView", "no Debug and no Display"),
    ("ItemView", "no Debug and no Display"),
    ("LayoutView", "no Debug and no Display"),
    ("MarkView", "no Debug and no Display"),
    ("EndView", "no Debug and no Display"),
    ("OrphanView", "no Debug and no Display"),
    ("PointView", "no Debug and no Display"),
    ("RectView", "no Debug and no Display"),
    ("PageView", "no Debug and no Display"),
    ("ProposalArgs", "no Debug and no Display"),
    ("ProposalView", "no Debug and no Display"),
    ("ProposeArgs", "no Debug and no Display"),
    ("RequestArgs", "no Debug and no Display"),
    ("RequestView", "no Debug and no Display"),
    ("Target", "no Debug and no Display"),
    ("WriteSettings", "no Debug and no Display"),
    (
        "ApprovalVia",
        "two unit variants: Debug prints the variant's name",
    ),
    ("NoAnnotations", "a unit struct: Debug prints its name"),
    ("NoArgs", "a struct with no fields"),
    (
        "ToolEffect",
        "three unit variants: Debug prints the variant's name",
    ),
    (
        "ToolSpec",
        "a static name and description, and JSON Schemas derived from types",
    ),
];

/// Variants of public enums with a field of a raw type (`registry::RAW`).
const RAW_VARIANTS: &[(&str, &str)] = &[
    ("EditOp::CreateFolder", NO_DEBUG),
    ("EditOp::DissolveFolder", NO_DEBUG),
    ("EditOp::Move", NO_DEBUG),
    ("EditOp::Pin", NO_DEBUG),
    ("EditOp::RenameFolder", NO_DEBUG),
    ("EditOp::ToLibrary", NO_DEBUG),
    ("EditOp::Unpin", NO_DEBUG),
    (
        "RequestState::Done",
        "Debug prints the outcome's length only (RequestState done row)",
    ),
    ("Target::Folder", NO_DEBUG),
    ("ToolError::BadArgs", TOOL_ERROR),
    ("ToolError::Decode", TOOL_ERROR),
    ("ToolError::Device", TOOL_ERROR),
    ("ToolError::Edit", TOOL_ERROR),
    ("ToolError::StaleBase", TOOL_ERROR),
    ("ToolError::Store", TOOL_ERROR),
    ("ToolError::TooMany", TOOL_ERROR),
    ("ToolError::UnknownTool", TOOL_ERROR),
];

const NO_DEBUG: &str = "the enum has no Debug and no Display: it is JSON for a model";
const TOOL_ERROR: &str =
    "Debug and Display print the error's kind only, never a field (ToolError rows)";

/// Crate-private types with `Debug`, and why it cannot print text of the phone.
const INTERNAL_DEBUG: &[(&str, &str)] = &[
    (
        "QueueEvent",
        "unit variants, an approval's source, and an outcome word from a match on `Outcome`",
    ),
    (
        "DraftDigest",
        "prints 16 hex digits of a SHA-256 over the draft's canonical form and pins",
    ),
];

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

/// The tools on the canary phone: a proposal that renames the canary folder to canary text, its
/// request, the human's approval, and every error a model's call can carry text into.
async fn tools_values(shown: &mut Shown) {
    use tidy_engine::tools::{
        ApplyError, EditOp, ProposalId, ProposeArgs, RequestId, RequestState, WriteSettings,
    };
    use tidy_engine::{ApprovalQueue, ApprovalVia, HumanTools, ToolError};

    let phone = Arc::new(canary_phone());
    let queue = ApprovalQueue::default();
    let human = HumanTools::new(
        phone.clone(),
        MemBackups::new(),
        Arc::new(MemStore::new()),
        queue.clone(),
        WriteSettings::default(),
    );
    let model = human.model();
    let layout = model.read_layout().await.expect("reads");
    let folder = layout
        .pages
        .iter()
        .flat_map(|p| &p.items)
        .find(|i| i.name.as_deref() == Some(FOLDER))
        .expect("the canary folder")
        .id
        .clone();
    let proposal = model
        .propose(ProposeArgs {
            base: layout.base.clone(),
            ops: vec![EditOp::RenameFolder {
                folder,
                name: format!("qzkNew {UDID}"),
            }],
        })
        .expect("plans");
    let request = model.request_apply(&proposal.proposal).expect("files");
    shown.add("ProposalId", &proposal.proposal);
    shown.add("RequestId", &request.request);
    shown.add("ProposalId given", &ProposalId(format!("qzk {UDID}")));
    shown.add("RequestId given", &RequestId(format!("r-qzk{UDID}")));
    shown.add(
        "RequestState done",
        &RequestState::Done {
            outcome: format!("qzk {UDID}"),
        },
    );
    tool_errors(shown, model, &layout.base).await;
    let grant = human
        .approve(&request.request, ApprovalVia::AppSheet)
        .await
        .expect("approves");
    shown.add("Grant", &grant);
    let approved = model.request_status(&request.request).expect("exists");
    shown.add("RequestState approved", &approved.state);
    let again = human
        .approve(&request.request, ApprovalVia::AppSheet)
        .await
        .expect_err("approved once");
    shown.add_display("ToolError NotPending", &again);
    shown.add("ApprovalQueue", &queue);
    shown.add("ModelTools", model);
    shown.add("HumanTools", &human);
    shown.add_display("ApplyError Expired", &ApplyError::Expired);
    shown.add_display(
        "ApplyError Tool",
        &ApplyError::Tool(ToolError::BadArgs {
            reason: format!("qzk {UDID}"),
        }),
    );
    assert_eq!(phone.sends(), 0);
}

/// Every error a model's call can carry text into, from calls on the canary phone.
async fn tool_errors(shown: &mut Shown, model: &ModelTools<SimPhone>, base: &str) {
    use serde_json::{Value, json};
    use tidy_engine::ToolError;

    let errors = [
        (
            "ToolError UnknownTool",
            model.call(&format!("qzk {UDID}"), Value::Null).await,
        ),
        (
            "ToolError BadArgs",
            model
                .call("propose", json!({"base": UDID, "qzk": FOLDER}))
                .await,
        ),
        (
            "ToolError Edit",
            model
                .call(
                    "propose",
                    json!({"base": base, "ops": [{"op": "dissolve_folder", "folder": FOLDER}]}),
                )
                .await,
        ),
        (
            "ToolError StaleBase",
            model
                .call("propose", json!({"base": UDID, "ops": []}))
                .await,
        ),
    ];
    for (what, got) in errors {
        shown.add_display(what, &got.expect_err(what));
    }
    shown.add_display(
        "ToolError Device",
        &ToolError::Device {
            reason: format!("qzk {UDID}"),
        },
    );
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
    tools_values(&mut shown).await;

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
