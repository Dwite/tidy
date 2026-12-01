//! G17, an independent oracle: no `Debug` or `Display` text of core shows text of the phone.
//!
//! Every string the phone (or a user) gives here is a canary: it starts with [`MARK`], and
//! nothing tidy writes on its own does. The test drives the public operations on those inputs
//! (decode, edit, `validate`, `build_payload`, `compare_readback`, `diff`, `replay`, the
//! inventory, the metrics, the error paths), formats every value and error it gets with `{:?}`, `{:#?}` and,
//! where there is one, `{}`, and checks that no text holds the mark.
//!
//! The oracle is a substring search, so it does not depend on how a type redacts. A new public
//! type goes in [`Shown::add`] or [`Shown::add_display`], one line each.
//!
//! The reveal paths (`describe`, `reveal`) must still give the text: the last checks prove the
//! canaries reach the values the oracle looks at.

#[path = "common/sim_kit.rs"]
mod sim_kit;

use std::fmt::{Debug, Display};
use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use sim_kit::{Read, inventory, plan, uuids};
use tidy_core::{
    CanonKey, ChangeSet, Container, DecodeError, Detail, DeviceError, DisplayId, Grid, HelperList,
    ItemId, Layout, Looks, Names, Place, RawInventory, RawMessage, RawMetrics, RawReply,
    ReadbackPolicy, Rejection, Session, Tile, Verdict, Violation, WidgetBody, WireFlags,
    WriteFacts, build_payload, canon, decode_inventory, diff, error_envelope, fingerprint, replay,
};
use tidy_sim::{App, Quirks, SbState, SimDevice};

/// Every canary holds this. No fixed text, type name or number of core does.
const MARK: &str = "qzk";

/// Key names of the icon-state schema. Every dictionary formatter in core is generic, so none
/// of them may show a key name either: a name at the wrong depth or under a reply the schema
/// does not cover is the phone's text.
const SCHEMA_KEYS: [&str; 6] = [
    "displayName",
    "displayIdentifier",
    "bundleIdentifier",
    "uniqueIdentifier",
    "webClipURL",
    "widgetIdentifier",
];

/// Everything the test formatted, by what it was.
#[derive(Default)]
struct Shown(Vec<(String, String)>);

impl Shown {
    /// `{:?}` and `{:#?}` of `v`.
    fn add(&mut self, what: &str, v: &impl Debug) {
        self.0.push((format!("{what} {{:?}}"), format!("{v:?}")));
        self.0.push((format!("{what} {{:#?}}"), format!("{v:#?}")));
    }

    /// `{:?}`, `{:#?}` and `{}` of `v`.
    fn add_display(&mut self, what: &str, v: &(impl Debug + Display)) {
        self.add(what, v);
        self.0.push((format!("{what} {{}}"), format!("{v}")));
    }

    fn assert_clean(&self) {
        assert!(self.0.len() > 40, "the table lost its entries");
        for (what, text) in &self.0 {
            assert!(!text.contains(MARK), "{what} shows a canary: {text}");
            for k in SCHEMA_KEYS {
                assert!(!text.contains(k), "{what} shows the key {k:?}: {text}");
            }
        }
    }
}

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn dict(pairs: &[(&str, Value)]) -> Value {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.insert((*k).to_owned(), v.clone());
    }
    Value::Dictionary(d)
}

fn binary(v: &Value) -> Bytes {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).expect("binary plist");
    Bytes::from(out)
}

fn reply(v: &Value) -> RawReply {
    RawReply::parse(binary(v)).expect("a binary reply")
}

fn message(v: &Value) -> RawMessage {
    RawMessage::parse(binary(v)).expect("a binary message")
}

fn app(id: &str) -> Value {
    dict(&[("bundleIdentifier", s(id)), ("displayIdentifier", s(id))])
}

const DOCK_APP: &str = "qzk.dock.app";
const APP_ONE: &str = "qzk.app.one";
const APP_TWO: &str = "qzk.app.two";
const APP_THREE: &str = "qzk.app.three";
const APP_FOUR: &str = "qzk.app.four";
const FOLDER: &str = "qzkFolderName";
const RENAMED: &str = "qzkRenamedFolder";
const LABEL: &str = "qzkLabelOfAppTwo";

/// A list-form reply in which every string is a canary: app ids, unknown keys and values at
/// two depths, a folder name and an unknown folder key, a web clip's id, title and URL, a single
/// widget's ids, a stack's element ids and selection, an opaque item's type and id.
///
/// `written` is the layout of the draft below, but with the old folder name: a phone that took
/// the moves and kept the name.
fn source_value(written: bool) -> Value {
    let mut one = app(APP_ONE);
    if let Value::Dictionary(d) = &mut one {
        d.insert("qzkItemKey".to_owned(), s("qzkItemValue"));
        d.insert(
            "qzkNestedKey".to_owned(),
            dict(&[
                ("qzkDeepKey", s("qzkDeepValue")),
                ("displayName", s("qzkDeepName")),
            ]),
        );
    }
    let folder = dict(&[
        ("listType", s("folder")),
        ("displayName", s(FOLDER)),
        ("qzkFolderKey", s("qzkFolderValue")),
        (
            "iconLists",
            Value::Array(vec![Value::Array(vec![app(APP_THREE), app(APP_FOUR)])]),
        ),
    ]);
    let clip = dict(&[
        ("displayIdentifier", s("qzkClipId")),
        ("displayName", s("qzkClipTitle")),
        ("webClipURL", s("https://qzkclip.invalid/path")),
    ]);
    let widget = dict(&[
        ("elementType", s("widget")),
        ("iconType", s("custom")),
        ("bundleIdentifier", s("qzk.widget.extension")),
        ("containerBundleIdentifier", s("qzk.widget.container")),
        ("widgetIdentifier", s("qzkWidgetKind")),
        ("displayIdentifier", s("qzkWidgetDisplay")),
        ("gridSize", s("small")),
        ("uniqueIdentifier", s("qzkWidgetUnique")),
        // A single widget's selection is its own id, or the phone gives it a new one (K6).
        ("userSelectedElementIdentifier", s("qzkWidgetUnique")),
    ]);
    let element = |n: &str| {
        dict(&[
            ("uniqueIdentifier", s(&format!("qzkElemUnique{n}"))),
            ("bundleIdentifier", s(&format!("qzk.elem.extension.{n}"))),
            ("containerBundleIdentifier", s(&format!("qzk.elem.app.{n}"))),
            ("widgetIdentifier", s(&format!("qzkElemKind{n}"))),
        ])
    };
    let stack = dict(&[
        ("iconType", s("custom")),
        ("displayIdentifier", s("qzkStackDisplay")),
        ("gridSize", s("small")),
        ("userSelectedElementIdentifier", s("qzkElemUniqueB")),
        ("elements", Value::Array(vec![element("A"), element("B")])),
    ]);
    let opaque = dict(&[
        ("elementType", s("qzkElementType")),
        ("displayIdentifier", s("qzkOpaqueDisplay")),
        ("gridSize", s("medium")),
    ]);
    let first = if written {
        vec![folder, clip]
    } else {
        vec![one, app(APP_TWO), folder, clip]
    };
    let mut pages = vec![Value::Array(vec![app(DOCK_APP)]), Value::Array(first)];
    if written {
        pages.push(Value::Array(vec![app(APP_TWO)]));
    }
    pages.extend([
        Value::Array(vec![widget]),
        Value::Array(vec![stack]),
        Value::Array(vec![opaque]),
    ]);
    Value::Array(pages)
}

/// The legacy dictionary form, with unknown top-level keys: a schema key name at the root and a
/// canary key holding a nested dictionary. Its widget has a canary display id.
fn legacy_value() -> Value {
    let widget = dict(&[
        ("elementType", s("widget")),
        ("iconType", s("custom")),
        ("displayIdentifier", s("qzkLegacyWidgetDisplay")),
        ("gridSize", s("small")),
        ("uniqueIdentifier", s("qzkLegacyWidgetUnique")),
    ]);
    dict(&[
        ("buttonBar", Value::Array(vec![app(DOCK_APP)])),
        (
            "iconLists",
            Value::Array(vec![
                Value::Array(vec![app(APP_ONE)]),
                Value::Array(vec![widget]),
            ]),
        ),
        ("displayName", s("qzkRootName")),
        (
            "qzkRootKey",
            dict(&[
                ("qzkRootNestedKey", s("qzkRootNestedValue")),
                ("displayName", s("qzkRootNestedName")),
            ]),
        ),
    ])
}

/// A sim phone whose installed apps have canary ids and labels. `missing` is left out.
fn phone(missing: Option<&str>) -> SimDevice {
    let mut state = SbState::empty();
    for id in [DOCK_APP, APP_ONE, APP_TWO, APP_THREE, APP_FOUR] {
        if Some(id) != missing {
            state.install(App::user(id, &format!("qzkLabel-{id}")));
        }
    }
    SimDevice::new(state, Quirks::ideal())
}

fn id(s: &str) -> ItemId {
    ItemId::Display(DisplayId::parse(s).expect("an id"))
}

fn folder_key(l: &Layout) -> tidy_core::FolderKey {
    l.pages()
        .iter()
        .flat_map(|p| p.tiles())
        .find_map(|t| match t {
            Tile::Folder(f) => Some(f.key()),
            _ => None,
        })
        .expect("a folder")
}

/// The source read, its session, the draft the session made, and the phone's answers.
struct World {
    grid: Arc<Grid>,
    looks: Looks,
    source: RawReply,
    session: Session,
    base: Layout,
    draft: Layout,
    legacy: Layout,
}

/// Decode both replies, then edit: rename the folder, move app two to a page of its own, send
/// app one to the App Library, and try to move an id that is not on the screen.
fn decode_and_edit(shown: &mut Shown) -> World {
    let grid = Arc::new(Grid::default());
    let source = reply(&source_value(false));
    shown.add("RawReply", &source);
    let looks = Looks::new();
    looks.saw(&source);
    let (mut session, notes) = Session::read(&source, grid.clone(), &looks).expect("decodes");
    shown.add("DecodeNote list", &notes);
    let base = session.base().clone();
    shown.add("Layout", &base);
    for p in base.pages() {
        shown.add("Page", p);
        for t in p.tiles() {
            shown.add("Tile", t);
        }
    }
    for t in base.dock() {
        shown.add("DockTile", t);
    }
    shown.add("Canon", &canon(&base));
    shown.add_display("Fingerprint", &fingerprint(&canon(&base)));

    let legacy_reply = reply(&legacy_value());
    let (legacy, legacy_notes) =
        Session::read(&legacy_reply, grid.clone(), &Looks::new()).expect("decodes");
    shown.add("RawReply legacy", &legacy_reply);
    shown.add("Layout legacy", legacy.base());
    shown.add("DecodeNote list legacy", &legacy_notes);

    let key = folder_key(&base);
    session.rename_folder(key, RENAMED).expect("renames");
    session.move_to_new_page(&id(APP_TWO), 1).expect("moves");
    let gone = session
        .to_library(&id(APP_ONE))
        .expect("goes to the library");
    shown.add("Icon to the library", &gone);
    let draft = session.layout().clone();
    shown.add("Layout draft", &draft);
    let missing = session.move_item(
        &id("qzk.not.on.screen"),
        Place {
            container: Container::Dock,
            index: 0,
        },
    );
    shown.add_display("EditError", &missing.expect_err("no such item"));
    World {
        grid,
        looks,
        source,
        session,
        base,
        draft,
        legacy: legacy.base().clone(),
    }
}

/// The change list, the names for it, and a replay that lands and one that is refused.
fn change_list(shown: &mut Shown, w: &World) -> (ChangeSet, Names) {
    let changes = diff(&w.base, &w.draft);
    shown.add("ChangeSet", &changes);
    for c in &changes {
        shown.add("Change", c);
    }
    let names = Names::for_layouts(&w.base, &w.draft).with_label(id(APP_TWO), LABEL);
    shown.add("Names", &names);
    shown.add("replay", &replay(&w.base, &w.draft, &w.base));
    shown.add("replay refused", &replay(&w.base, &w.draft, &w.legacy));
    (changes, names)
}

/// The inventory, a valid write and its payload, and a write refused because app two is not
/// installed.
fn write_path(shown: &mut Shown, w: &World) -> Rejection {
    let src = Read {
        reply: w.source.clone(),
        session: Session::read(&w.source, w.grid.clone(), &Looks::new())
            .expect("decodes")
            .0,
    };
    let inv = inventory(&phone(None));
    shown.add("Inventory", &inv);
    for a in inv.iter() {
        shown.add("InstalledApp", a);
    }
    let flags = WireFlags::default();
    let validated = plan(&src, &inv, &w.draft, flags).expect("the draft is a valid write");
    shown.add("Validated", &validated);
    for warning in validated.warnings() {
        shown.add_display("Warning", warning);
    }
    shown.add(
        "WirePayload",
        &build_payload(&validated, &inv, &mut uuids()).expect("builds"),
    );
    let short = inventory(&phone(Some(APP_TWO)));
    let rejection = plan(&src, &short, &w.draft, flags).expect_err("app two is not installed");
    assert!(
        rejection
            .violations()
            .iter()
            .any(|v| matches!(v, Violation::NotInstalled(_))),
        "{rejection:?}"
    );
    shown.add_display("Rejection", &rejection);
    for v in rejection.violations() {
        shown.add_display("Violation", v);
    }
    rejection
}

/// The phone took the moves and kept the old folder name: a mismatch.
fn readback(shown: &mut Shown, w: &mut World) -> Verdict {
    let back = reply(&source_value(true));
    w.looks.saw(&back);
    let verdict = w
        .session
        .compare_readback(
            &back,
            w.grid.clone(),
            &w.source,
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        )
        .expect("compares");
    assert!(matches!(verdict, Verdict::Mismatch(_)), "{verdict:?}");
    shown.add("Verdict", &verdict);
    if let Verdict::Mismatch(m) = &verdict {
        for one in m {
            shown.add("Mismatch", one);
        }
    }
    verdict
}

/// Errors that carry text of the phone or of a parser: an error envelope on a read and on a
/// readback, malformed plists, an unknown metrics key, an Installation Proxy error, device
/// errors. Returns the read's error.
fn error_paths(shown: &mut Shown, w: &mut World) -> DecodeError {
    let envelope = reply(&dict(&[("error", s("qzkSpringBoardSaid"))]));
    let said = Session::read(&envelope, w.grid.clone(), &Looks::new()).expect_err("an envelope");
    assert!(matches!(&said, DecodeError::DeviceSaid(_)), "{said:?}");
    shown.add_display("DecodeError", &said);
    shown.add("error_envelope", &error_envelope(&envelope));
    w.looks.saw(&envelope);
    let on_readback = w
        .session
        .compare_readback(
            &envelope,
            w.grid.clone(),
            &w.source,
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        )
        .expect_err("an envelope");
    shown.add_display("DecodeError readback", &on_readback);
    for (what, bytes) in [
        ("binary garbage", &b"bplist00qzkGarbageAfterTheMagic"[..]),
        (
            "XML tag",
            b"<?xml version=\"1.0\"?><plist version=\"1.0\"><qzkTag/></plist>",
        ),
        (
            "XML unclosed",
            b"<plist version=\"1.0\"><dict><key>qzkKey</key><string>qzkValue</plist>",
        ),
        (
            "XML mismatched",
            b"<plist version=\"1.0\"><string>qzkText</qzkWrong></plist>",
        ),
        ("not UTF-8", b"\xffqzk"),
    ] {
        if let Err(e) = RawMessage::parse(Bytes::copy_from_slice(bytes)) {
            shown.add_display(&format!("RawError message {what}"), &e);
        }
        if let Err(e) = RawReply::parse(Bytes::copy_from_slice(bytes)) {
            shown.add_display(&format!("RawError reply {what}"), &e);
        }
    }
    let metrics = RawMetrics::new(reply(&dict(&[("qzkMetricKey", s("qzkMetricValue"))])));
    shown.add("RawMetrics", &metrics);
    shown.add_display(
        "MetricsError",
        &Grid::from_metrics(&metrics).expect_err("no known key"),
    );
    let inv_error = message(&dict(&[
        ("LookupResult", dict(&[])),
        ("Error", s("qzkInstallationProxySaid")),
    ]));
    let complete = message(&dict(&[("Status", s("Complete"))]));
    let raw_inv = RawInventory::new(inv_error, &complete).expect("a complete reply");
    shown.add("RawInventory", &raw_inv);
    shown.add_display(
        "InventoryError",
        &decode_inventory(&raw_inv, &HelperList::default()).expect_err("an error"),
    );
    shown.add_display(
        "DeviceError DeviceSaid",
        &DeviceError::DeviceSaid(Detail::new("qzkLockdownSaid")),
    );
    shown.add_display(
        "DeviceError Transport",
        &DeviceError::Transport(Detail::new("qzkTransportSaid")),
    );
    said
}

#[test]
fn no_debug_or_display_text_of_core_shows_text_of_the_phone() {
    let mut shown = Shown::default();
    let mut w = decode_and_edit(&mut shown);
    let (changes, names) = change_list(&mut shown, &w);
    let rejection = write_path(&mut shown, &w);
    let verdict = readback(&mut shown, &mut w);
    let said = error_paths(&mut shown, &mut w);

    shown.assert_clean();

    // The reveal paths still give the text, so the canaries reached what the oracle read.
    let text = changes.describe(&names);
    assert!(text.contains(RENAMED) && text.contains(LABEL), "{text}");
    assert!(rejection.reveal().to_string().contains(APP_TWO));
    let DecodeError::DeviceSaid(d) = said else {
        unreachable!()
    };
    assert_eq!(d.reveal(), "qzkSpringBoardSaid");
    let Verdict::Mismatch(m) = verdict else {
        unreachable!()
    };
    assert!(
        m.iter().flat_map(|m| &m.expected).any(|k| matches!(
            k,
            CanonKey::Folder { name, .. } if name.reveal() == RENAMED
        )),
        "the mismatch holds the renamed folder"
    );
    let Tile::Widget(widget) = &w.base.pages()[1].tiles()[0] else {
        panic!("a widget")
    };
    assert!(matches!(
        widget.body(),
        WidgetBody::Single { unique: Some(u), .. } if u.reveal() == "qzkWidgetUnique"
    ));
}
