//! G17, an independent oracle: no `Debug` or `Display` text of core shows text of the phone.
//!
//! Every string the phone (or a user) gives here is a canary: it starts with [`MARK`], and
//! nothing tidy writes on its own does. The test drives the public operations on those inputs
//! (decode, edit, `validate`, `build_payload`, `compare_readback`, `diff`, `replay`, the
//! inventory, the metrics, the error paths), formats every value and error it gets with `{:?}`, `{:#?}` and,
//! where there is one, `{}`, and checks that no text holds the mark.
//!
//! The oracle is a substring search, so it does not depend on how a type redacts. A new public
//! type goes in [`Shown::add`] or [`Shown::add_display`], one line each, and its name in
//! [`COVERED`]: the table must hold exactly the named entries, so a lost entry fails the test.
//!
//! The type registry (`common/registry.rs`) reads core's sources: every public type must be the
//! outermost type of a row here, or be in [`SAFE`] with the reason it cannot print text of the
//! phone. A `pub type` alias counts as its target, which must be a type of core, or has a safe
//! entry of its own. A variant with a field of a raw type (`String`, bytes, a plist value) must be
//! named in [`RAW_VARIANTS`], so a new one on a checked enum fails the test. A type with `Display` needs a `{}` row. Each private type ([`PRIVATE`]) has rows of its
//! own, and every optional private field of a public type ([`registry::Api::optional_private`])
//! must be filled in the fixture: the test checks each is `Some` before it formats anything.
//!
//! A UDID is hex, so it cannot hold the mark. The values that hold one (a [`Udid`], a
//! [`DeviceInfo`], a write's [`Source`]) are checked for the UDID and for every 4 characters of
//! it but `0000`. A non-canonical binary date is checked for its bits, in hex and in decimal.
//!
//! The reveal paths (`describe`, `reveal`) must still give the text: the last checks prove the
//! canaries reach the values the oracle looks at.

#[path = "common/registry.rs"]
mod registry;
#[path = "common/sim_kit.rs"]
mod sim_kit;

use std::collections::BTreeSet;
use std::fmt::{Debug, Display};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use bytes::Bytes;
use plist::{Date, Dictionary, Value};
use sim_kit::{Read, inventory, metrics_grid, plan, uuids};
use tidy_core::annot::{
    Anchor, AnnotError, AnnotationContext, AnnotationKind, Annotations, Author, ContextLimits,
    Geometry, GeometryError, GridPt, GridRect, ItemRef, Note, ProposalId, Stroke, StrokeError,
    Surface, Tone,
};
use tidy_core::{
    AbortReason, ApplyConfig, ApplyState, BackupId, Cell, Event, Identity, Lock, Looked, Observed,
    Outcome, PhoneRead, PinBook, PinChange, Plan, Readback, Record, Seen, Sent, Storage, WriteKind,
    decode_journal, pending, reconcile, step,
};
use tidy_core::{
    CanonKey, ChangeSet, Container, DecodeError, DecodeNote, Detail, DeviceError, DeviceInfo,
    DisplayId, DockTile, ElemKey, Folder, FolderName, Grid, HelperList, Icon, IconKind, ItemId,
    Layout, Looks, Names, Place, PngBytes, RawError, RawInventory, RawMessage, RawMetrics,
    RawReply, ReadbackPolicy, Rejection, Session, Source, Tile, Transport, Udid, Verdict,
    Violation, WidgetBody, WidgetKey, WireFlags, WriteContext, WriteFacts, build_payload, canon,
    decode_inventory, diff, error_envelope, fingerprint, replay,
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

/// A UDID of the fake pattern (O§13) whose every 4 characters but `0000` are rare in other text.
const UDID: &str = "0000000c-0ffeec0ffeec0ffe";

/// A binary date under 1 ns after 2001: not in canonical form.
const NON_CANONICAL_SECS: f64 = 1e-12;

/// Every entry of the table, by name. Each must be there, and nothing else.
const COVERED: &[&str] = &[
    "AbortReason",
    "AnnotError",
    "Anchor",
    "Annotation",
    "AnnotationContext",
    "AnnotationKind",
    "Annotations",
    "Annotations unbound",
    "Author",
    "ApplyState",
    "BadApplyId",
    "BadBackupId",
    "BundleId",
    "Canon",
    "CanonKey",
    "Cause",
    "Change",
    "ChangeSet",
    "Conflict",
    "ConflictReason",
    "DecodeError",
    "DecodeError readback",
    "DecodeNote",
    "DecodeNote list",
    "DecodeNote list legacy",
    "Detail",
    "DeviceError DeviceSaid",
    "DeviceError Transport",
    "DeviceInfo",
    "DiskError",
    "DiskError version",
    "DisplayId",
    "DockTile",
    "EditError",
    "Effect",
    "ElemKey",
    "Event",
    "FailKind",
    "Fingerprint",
    "Folder",
    "FolderName default",
    "FolderPage",
    "Geometry",
    "GeometryError",
    "Grid",
    "GridSource",
    "HelperList",
    "Hit",
    "Icon to the library",
    "IconKind",
    "Identity",
    "InstalledApp",
    "Inventory",
    "InventoryError",
    "ItemId",
    "ItemRef",
    "JournalError",
    "Layer",
    "Layout",
    "Layout draft",
    "Layout legacy",
    "Looked",
    "Looks",
    "Lost",
    "MetricsError",
    "Mismatch",
    "Names",
    "Note",
    "NoteKey",
    "Observed",
    "Next",
    "Offer",
    "OfferEvent",
    "OfferKey",
    "OfferSource",
    "OfferState",
    "Opaque",
    "Orphan",
    "Outcome",
    "Page",
    "PagePins reattach",
    "Pending",
    "PhoneRead",
    "PinBook",
    "PinBookError",
    "PngBytes",
    "PrivateText",
    "RawDict",
    "RawError message XML mismatched",
    "RawError message XML tag",
    "RawError message XML unclosed",
    "RawError message binary garbage",
    "RawError message non-canonical date",
    "RawError message not UTF-8",
    "RawError reply XML mismatched",
    "RawError reply XML tag",
    "RawError reply XML unclosed",
    "RawError reply binary garbage",
    "RawError reply non-canonical date",
    "RawError reply not UTF-8",
    "RawInventory",
    "RawMessage",
    "RawMetrics",
    "RawReply",
    "RawReply legacy",
    "Readback",
    "Rebased",
    "Record",
    "Refusal",
    "Rejection",
    "ReplayRefused",
    "Replayed",
    "Resolution",
    "Resolved",
    "Seen",
    "SettlePolicy",
    "Session",
    "Slot",
    "Source",
    "Storage",
    "Stroke",
    "StrokeError",
    "Surface",
    "Taken",
    "Tile",
    "Udid",
    "Validated",
    "Verdict",
    "Violation",
    "Warning",
    "Widget",
    "WidgetBody",
    "WidgetKey stack",
    "WirePayload",
    "WriteContext",
    "error_envelope",
    "replay",
    "replay conflicts",
    "replay refused",
];

/// The private types: each has rows of its own, with `{}` when it has `Display`. The macro-made
/// ones are checked against the sources; [`Detail`] and [`PngBytes`] are named here.
const PRIVATE: &[&str] = &[
    "BundleId",
    "Detail",
    "DisplayId",
    "NoteKey",
    "PngBytes",
    "PrivateText",
    "Udid",
];

/// Public types of core that no row formats, and why none can print text of the phone. A type
/// that holds a private type counts on that type's own rows.
const SAFE: &[(&str, &str)] = &[
    ("BadCoord", "unit error, fixed text"),
    ("Gone", "fixed words"),
    ("GridPt", "two numbers"),
    ("GridRect", "four numbers"),
    ("LayerId", "a counter"),
    ("MarkId", "a counter"),
    ("ProposalId", "Debug prints 2 bytes of a hash of a plan"),
    ("Tone", "fixed words"),
    (
        "ApplyId",
        "an id the app makes for one apply; parse takes only [a-z0-9-], and no read gives one",
    ),
    ("ApplyConfig", "numbers, durations and a flag"),
    (
        "BackupId",
        "a file name tidy makes from a clock and a counter; no read gives one",
    ),
    ("ConfigError", "fixed words"),
    ("ContentDigest", "Debug prints 16 hex digits of a SHA-256"),
    ("Decision", "fixed words"),
    ("Ended", "fixed words"),
    ("GridDigest", "Debug prints 16 hex digits of a SHA-256"),
    ("Mark", "fixed words"),
    (
        "PagePins",
        "an alias of a Vec of DisplayId (row DisplayId) and cells; the row 'PagePins reattach' formats one",
    ),
    ("PinChange", "fixed words"),
    ("PinMark", "fixed words"),
    ("PinStatus", "fixed words"),
    (
        "Plan",
        "a PinChange, a WriteKind and Unverifiable values: fixed words",
    ),
    ("Recovery", "fixed words"),
    (
        "SettleWindow",
        "fixed words, a number, and a slice of Unverifiable: fixed words",
    ),
    ("Lock", "fixed words"),
    ("Sent", "fixed words"),
    (
        "Write",
        "a PinChange, a Sent, a WriteKind and Unverifiable values: fixed words",
    ),
    ("WriteKind", "fixed words"),
    ("AddedApps", "fixed words"),
    ("AnonId", "a content hash and a count"),
    ("AppType", "a fixed type name from tidy and a flag"),
    ("BadPageUuid", "unit error, fixed text"),
    ("BadUdid", "unit error, fixed text"),
    ("Cell", "a cell number"),
    ("Container", "a page or folder key and an index"),
    ("ContainerKind", "fixed words"),
    ("ContextLimits", "a number and a ContextScope"),
    (
        "ContextScope",
        "fixed words, a Surface of keys, and mark numbers",
    ),
    ("DatePrecision", "fixed words"),
    ("DecodeLimits", "numbers"),
    ("EmptyId", "unit error, fixed text"),
    ("FolderKey", "a session counter"),
    ("FootprintTable", "an alias of an array of cell numbers"),
    ("Footprints", "numbers"),
    ("FrameError", "fixed text and numbers"),
    ("ItemRefError", "fixed words"),
    (
        "History",
        "crate-private module, out of callers' reach; prints inside the Session row",
    ),
    ("IgnoredHidden", "fixed words"),
    ("InventoryFault", "fixed text from tidy (&'static str)"),
    ("InventoryStamp", "Debug prints a fixed word, not the hash"),
    ("ItemKind", "fixed words"),
    ("KeepRule", "fixed text"),
    ("KeyKind", "fixed words"),
    ("KeysExhausted", "a KeyKind"),
    ("KindTag", "fixed words"),
    (
        "LayoutError",
        "keys, counts, a PlaceError and ItemId (row ItemId)",
    ),
    (
        "NonEmptyVec",
        "generic: prints its elements, each with its own Debug",
    ),
    ("NoteSite", "fixed words and a page number"),
    ("Op", "fixed words"),
    ("PageKey", "a session counter"),
    ("PageLock", "ItemId (row ItemId) or a fixed word"),
    (
        "PageUuid",
        "a random UUID tidy makes for a page; no read gives one",
    ),
    ("Part", "fixed words and keys"),
    ("PayloadError", "fixed text, counts and page keys"),
    ("Pins", "ItemId (row ItemId) and cells"),
    ("PitfallHint", "fixed words"),
    ("Place", "a Container and an index"),
    ("PlaceError", "counts, cells and ItemId (row ItemId)"),
    ("PlistFormat", "fixed words"),
    ("ReadOnly", "fixed words"),
    ("ReadbackPolicy", "an AddedApps"),
    (
        "Revealed",
        "the reveal path: its Display names ids for a person on purpose; no Debug",
    ),
    ("SelfCheckError", "fixed text, page keys and a KeepRule"),
    ("Shape", "fixed words"),
    (
        "Shown",
        "the reveal path's quoting: made from `reveal` text inside Revealed; no Debug of its own",
    ),
    ("Site", "fixed words and counts"),
    ("StateForm", "fixed words"),
    ("TargetHeld", "a SHA-256, counters and a Grid (row Grid)"),
    (
        "Tolerance",
        "lists of DisplayId and BundleId (rows of their own) and counts",
    ),
    ("Transport", "fixed words"),
    ("Unproven", "fixed words"),
    ("Unverifiable", "fixed words"),
    ("Written", "a fieldless enum"),
    ("Validator", "no Debug and no Display"),
    ("WebItemRemoval", "fixed words"),
    ("WidgetSize", "fixed words"),
    ("WireFlags", "fixed words and a flag"),
    ("WriteFacts", "sets of BundleId (row BundleId)"),
    ("WriteLimits", "numbers"),
];

/// Variants of public enums with a field of a raw type (`registry::RAW`), and the table entry that
/// formats one or why none can print text of the phone.
const RAW_VARIANTS: &[(&str, &str)] = &[];

/// One formatted value: its table name, its outermost type, the format, the text, and the text it
/// must not hold besides the mark and the schema keys.
struct Row {
    what: String,
    ty: String,
    format: &'static str,
    text: String,
    secrets: Vec<String>,
}

/// Everything the test formatted, by what it was.
#[derive(Default)]
struct Shown(Vec<Row>);

impl Shown {
    /// `{:?}` and `{:#?}` of `v`.
    fn add<T: Debug + ?Sized>(&mut self, what: &str, v: &T) {
        self.add_hiding(what, v, &[]);
    }

    /// `{:?}`, `{:#?}` and `{}` of `v`.
    fn add_display<T: Debug + Display + ?Sized>(&mut self, what: &str, v: &T) {
        self.add_display_hiding(what, v, &[]);
    }

    /// As [`Shown::add`], and no text holds any of `secrets`.
    fn add_hiding<T: Debug + ?Sized>(&mut self, what: &str, v: &T, secrets: &[String]) {
        let ty = std::any::type_name::<T>();
        for (format, text) in [("{:?}", format!("{v:?}")), ("{:#?}", format!("{v:#?}"))] {
            self.push(what, ty, format, text, secrets);
        }
    }

    /// As [`Shown::add_display`], and no text holds any of `secrets`.
    fn add_display_hiding<T: Debug + Display + ?Sized>(
        &mut self,
        what: &str,
        v: &T,
        secrets: &[String],
    ) {
        self.add_hiding(what, v, secrets);
        let ty = std::any::type_name::<T>();
        self.push(what, ty, "{}", format!("{v}"), secrets);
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

    /// Every public type of core is formatted here or named in [`SAFE`] (see the module docs).
    fn assert_every_type_checked(&self, api: &registry::Api) {
        let rows: Vec<(String, &'static str)> =
            self.0.iter().map(|r| (r.ty.clone(), r.format)).collect();
        registry::check(api, &rows, SAFE, PRIVATE);
        registry::check_raw_variants(api, RAW_VARIANTS);
    }

    fn assert_clean(&self) {
        let covered: BTreeSet<&str> = self.0.iter().map(|r| r.what.as_str()).collect();
        let expected: BTreeSet<&str> = COVERED.iter().copied().collect();
        assert_eq!(
            covered, expected,
            "the table must hold exactly the named entries"
        );
        for Row {
            what,
            format,
            text,
            secrets,
            ..
        } in &self.0
        {
            assert!(
                !text.contains(MARK),
                "{what} {format} shows a canary: {text}"
            );
            for k in SCHEMA_KEYS {
                assert!(
                    !text.contains(k),
                    "{what} {format} shows the key {k:?}: {text}"
                );
            }
            for s in secrets {
                assert!(
                    !text.contains(s.as_str()),
                    "{what} {format} shows {s:?}: {text}"
                );
            }
        }
    }
}

/// The UDID and every 4 characters of it but `0000`, in either case.
fn udid_secrets() -> Vec<String> {
    let chars: Vec<char> = UDID.chars().collect();
    let mut out = vec![UDID.to_owned(), UDID.to_ascii_uppercase()];
    for w in chars.windows(4) {
        let s: String = w.iter().collect();
        if s != "0000" {
            out.push(s.to_ascii_uppercase());
            out.push(s);
        }
    }
    out
}

/// The bits of [`NON_CANONICAL_SECS`] in hex and in decimal.
fn date_secrets() -> Vec<String> {
    let bits = NON_CANONICAL_SECS.to_bits();
    vec![
        format!("{bits:x}"),
        format!("{bits:X}"),
        bits.to_string(),
        format!("{NON_CANONICAL_SECS:e}"),
    ]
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
const APP_FIVE: &str = "qzk.app.five";
const LABEL: &str = "qzkLabelOfAppTwo";
const DEFAULT_FOLDER: &str = "qzkDefaultFolderName";
const STACK_UNIQUE: &str = "qzkStackUnique";

/// Which phone state [`source_value`] gives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    /// The read the draft starts from.
    Read,
    /// The layout of the draft below, but with the old folder name: a phone that took the moves
    /// and kept the name.
    Written,
    /// The read with apps one and two swapped: the user changed the phone after the read.
    PhoneEdited,
}

/// A list-form reply in which every string is a canary: app ids, unknown keys and values at
/// two depths, a folder name and an unknown folder key, a folder with only a default name, a
/// web clip's id, title and URL, a single widget's ids, a stack's own ids, kind and container,
/// its elements' ids and its selection, an opaque item's type and id.
fn source_value(form: Form) -> Value {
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
            ("displayIdentifier", s(&format!("qzkElemDisplay{n}"))),
            ("bundleIdentifier", s(&format!("qzk.elem.extension.{n}"))),
            ("containerBundleIdentifier", s(&format!("qzk.elem.app.{n}"))),
            ("widgetIdentifier", s(&format!("qzkElemKind{n}"))),
        ])
    };
    let stack = dict(&[
        ("iconType", s("custom")),
        ("displayIdentifier", s("qzkStackDisplay")),
        ("uniqueIdentifier", s(STACK_UNIQUE)),
        ("widgetIdentifier", s("qzkStackKind")),
        ("containerBundleIdentifier", s("qzk.stack.container")),
        ("gridSize", s("small")),
        ("userSelectedElementIdentifier", s("qzkElemUniqueB")),
        ("elements", Value::Array(vec![element("A"), element("B")])),
    ]);
    let opaque = dict(&[
        ("elementType", s("qzkElementType")),
        ("displayIdentifier", s("qzkOpaqueDisplay")),
        ("gridSize", s("medium")),
    ]);
    // No `displayName`: the phone shows `defaultDisplayName`.
    let default_folder = dict(&[
        ("listType", s("folder")),
        ("defaultDisplayName", s(DEFAULT_FOLDER)),
        (
            "iconLists",
            Value::Array(vec![Value::Array(vec![app(APP_FIVE)])]),
        ),
    ]);
    let first = match form {
        Form::Read => vec![one, app(APP_TWO), folder, clip],
        Form::Written => vec![folder, clip],
        Form::PhoneEdited => vec![app(APP_TWO), one, folder, clip],
    };
    let mut pages = vec![Value::Array(vec![app(DOCK_APP)]), Value::Array(first)];
    if form == Form::Written {
        pages.push(Value::Array(vec![app(APP_TWO)]));
    }
    pages.extend([
        Value::Array(vec![widget]),
        Value::Array(vec![stack]),
        Value::Array(vec![opaque]),
        Value::Array(vec![default_folder]),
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
    for id in [DOCK_APP, APP_ONE, APP_TWO, APP_THREE, APP_FOUR, APP_FIVE] {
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

/// The folder name of the folder that has only a default name.
fn default_folder_name(l: &Layout) -> FolderName {
    l.pages()
        .iter()
        .flat_map(|p| p.tiles())
        .find_map(|t| match t {
            Tile::Folder(f) if matches!(f.name(), FolderName::Default { .. }) => {
                Some(f.name().clone())
            }
            _ => None,
        })
        .expect("a folder with a default name")
}

/// The canonical key of the stack's body.
fn stack_key(l: &Layout) -> WidgetKey {
    canon(l)
        .pages()
        .iter()
        .flatten()
        .find_map(|k| match k {
            CanonKey::Widget {
                body: body @ WidgetKey::Stack { .. },
                ..
            } => Some(body.clone()),
            _ => None,
        })
        .expect("a stack")
}

/// Rows of an icon's parts: its id, kind and raw dictionary, and its bundle id.
fn icon_parts(shown: &mut Shown, i: &Icon) {
    shown.add("ItemId", i.id());
    shown.add("IconKind", i.kind());
    shown.add("RawDict", i.raw());
    if let IconKind::App { bundle } = i.kind() {
        assert!(bundle.reveal().contains(MARK));
        shown.add_display("BundleId", bundle);
    }
}

/// Rows of a folder's parts: the folder, its name, its pages and their icons.
fn folder_parts(shown: &mut Shown, f: &Folder) {
    shown.add("Folder", f);
    if let FolderName::Custom(name) = f.name() {
        assert!(name.reveal().contains(MARK));
        shown.add_display("PrivateText", name);
    }
    for p in f.pages() {
        shown.add("FolderPage", p);
        for i in p.icons() {
            icon_parts(shown, i);
        }
    }
}

/// Rows of the parts of one tile.
fn tile_parts(shown: &mut Shown, t: &Tile) {
    match t {
        Tile::Icon(i) => icon_parts(shown, i),
        Tile::Folder(f) => folder_parts(shown, f),
        Tile::Widget(w) => {
            shown.add("Widget", w);
            shown.add("WidgetBody", w.body());
            shown.add("RawDict", w.raw());
            shown.add("ItemId", w.id());
            assert!(w.display().reveal().contains(MARK));
            shown.add_display("DisplayId", w.display());
        }
        Tile::Opaque(o) => {
            shown.add("Opaque", o);
            shown.add("RawDict", o.raw());
        }
    }
}

/// Rows of every key of a canonical form, at every depth, and of a stack's elements.
fn canon_parts(shown: &mut Shown, keys: &[CanonKey]) {
    for k in keys {
        shown.add("CanonKey", k);
        match k {
            CanonKey::Folder { pages, .. } => pages.iter().for_each(|p| canon_parts(shown, p)),
            CanonKey::Widget {
                body: WidgetKey::Stack { elements, .. },
                ..
            } => elements.iter().for_each(|e| shown.add("ElemKey", e)),
            _ => {}
        }
    }
}

/// Core's public types, read from its sources.
fn core_api() -> registry::Api {
    registry::scan(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        PRIVATE,
    )
}

/// For each optional private field of a public type, by its registry name: whether the fixture
/// fills it everywhere it can occur.
struct Filled(Vec<(&'static str, bool)>);

impl Filled {
    /// The names are exactly the registry's, and every field is filled.
    fn assert_all(&self) {
        let names: BTreeSet<&str> = self.0.iter().map(|(n, _)| *n).collect();
        let api = core_api();
        let want: BTreeSet<&str> = api.optional_private.iter().map(String::as_str).collect();
        assert_eq!(
            names, want,
            "the fixture must check exactly the optional private fields of core"
        );
        for (name, ok) in &self.0 {
            assert!(
                ok,
                "the fixture leaves {name} empty, so its canary never reaches the oracle"
            );
        }
    }
}

/// True when `v` is not empty and all true.
fn every(v: impl IntoIterator<Item = bool>) -> bool {
    let v: Vec<bool> = v.into_iter().collect();
    !v.is_empty() && v.iter().all(|b| *b)
}

/// Which optional private fields `base` fills: every widget, stack, element and default-named
/// folder of the read must have each one.
fn filled(base: &Layout) -> Filled {
    let keys: Vec<CanonKey> = canon(base).pages().iter().flatten().cloned().collect();
    let widgets: Vec<(&Option<_>, &Option<_>, &WidgetKey)> = keys
        .iter()
        .filter_map(|k| match k {
            CanonKey::Widget {
                kind,
                container,
                body,
                ..
            } => Some((kind, container, body)),
            _ => None,
        })
        .collect();
    let elements: Vec<&ElemKey> = widgets
        .iter()
        .filter_map(|(_, _, b)| match b {
            WidgetKey::Stack { elements, .. } => Some(elements),
            WidgetKey::Single(_) => None,
        })
        .flatten()
        .collect();
    let tiles: Vec<&Tile> = base.pages().iter().flat_map(|p| p.tiles()).collect();
    let bodies: Vec<&WidgetBody> = tiles
        .iter()
        .filter_map(|t| match t {
            Tile::Widget(w) => Some(w.body()),
            _ => None,
        })
        .collect();
    let defaults: Vec<bool> = tiles
        .iter()
        .filter_map(|t| match t {
            Tile::Folder(f) => match f.name() {
                FolderName::Default {
                    default_display_name,
                } => Some(default_display_name.is_some()),
                FolderName::Custom(_) => None,
            },
            _ => None,
        })
        .collect();
    let single = |f: fn(&WidgetBody) -> Option<bool>| every(bodies.iter().filter_map(|b| f(b)));
    let elem = |f: fn(&ElemKey) -> bool| every(elements.iter().map(|e| f(e)));
    Filled(vec![
        (
            "CanonKey::Widget.container",
            every(widgets.iter().map(|w| w.1.is_some())),
        ),
        (
            "CanonKey::Widget.kind",
            every(widgets.iter().map(|w| w.0.is_some())),
        ),
        ("ElemKey.bundle", elem(|e| e.bundle.is_some())),
        ("ElemKey.container", elem(|e| e.container.is_some())),
        ("ElemKey.display", elem(|e| e.display.is_some())),
        ("ElemKey.unique", elem(|e| e.unique.is_some())),
        ("ElemKey.widget", elem(|e| e.widget.is_some())),
        ("FolderName::Default.default_display_name", every(defaults)),
        (
            "WidgetBody::Single.selected",
            single(|b| match b {
                WidgetBody::Single { selected, .. } => Some(selected.is_some()),
                WidgetBody::Stack { .. } => None,
            }),
        ),
        (
            "WidgetBody::Single.unique",
            single(|b| match b {
                WidgetBody::Single { unique, .. } => Some(unique.is_some()),
                WidgetBody::Stack { .. } => None,
            }),
        ),
        (
            "WidgetBody::Stack.selected",
            single(|b| match b {
                WidgetBody::Stack { selected, .. } => Some(selected.is_some()),
                WidgetBody::Single { .. } => None,
            }),
        ),
        (
            "WidgetKey::Single.0",
            every(widgets.iter().filter_map(|w| match w.2 {
                WidgetKey::Single(id) => Some(id.is_some()),
                WidgetKey::Stack { .. } => None,
            })),
        ),
        (
            "WidgetKey::Stack.unique",
            every(widgets.iter().filter_map(|w| match w.2 {
                WidgetKey::Stack { unique, .. } => Some(unique.is_some()),
                WidgetKey::Single(_) => None,
            })),
        ),
    ])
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
    let source = reply(&source_value(Form::Read));
    shown.add("RawReply", &source);
    let looks = Looks::new();
    looks.saw(&source);
    let (mut session, notes) = Session::read(&source, grid.clone(), &looks).expect("decodes");
    shown.add("DecodeNote list", &notes);
    let base = session.base().clone();
    filled(&base).assert_all();
    shown.add("Layout", &base);
    for p in base.pages() {
        shown.add("Page", p.as_ref());
        for t in p.tiles() {
            shown.add("Tile", t);
            tile_parts(shown, t);
        }
    }
    for t in base.dock() {
        shown.add("DockTile", t);
        match t {
            DockTile::Icon(i) => icon_parts(shown, i),
            DockTile::Folder(f) => folder_parts(shown, f),
        }
    }
    shown.add("Canon", &canon(&base));
    for keys in canon(&base).pages() {
        canon_parts(shown, keys);
    }
    shown.add("FolderName default", &default_folder_name(&base));
    shown.add("WidgetKey stack", &stack_key(&base));
    shown.add_display("Fingerprint", &fingerprint(&canon(&base)));

    let legacy_reply = reply(&legacy_value());
    let (legacy, legacy_notes) =
        Session::read(&legacy_reply, grid.clone(), &Looks::new()).expect("decodes");
    shown.add("RawReply legacy", &legacy_reply);
    shown.add("Layout legacy", legacy.base());
    shown.add("DecodeNote list legacy", &legacy_notes);
    let mut keys = 0;
    for n in notes.iter().chain(&legacy_notes) {
        shown.add("DecodeNote", n);
        if let DecodeNote::UnknownTopLevelKey(k) = n {
            keys += 1;
            shown.add_display("NoteKey", k);
        }
    }
    assert!(keys > 0, "the legacy reply has unknown top-level keys");

    let key = folder_key(&base);
    session.rename_folder(key, RENAMED).expect("renames");
    session.move_to_new_page(&id(APP_TWO), 1).expect("moves");
    let gone = session
        .to_library(&id(APP_ONE))
        .expect("goes to the library");
    shown.add("Icon to the library", &gone);
    shown.add("Session", &session);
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

/// The annotation model (O§10): marks that hold canary ids and notes, their resolution against a
/// layout, their context for a model, their geometry and their errors.
#[allow(clippy::too_many_lines)] // one walk through the annotation values
fn annotation_path(shown: &mut Shown, w: &World) {
    let note = |t: &str| Note::new(t).expect("a note");
    let (page, geometry) = w
        .base
        .pages()
        .iter()
        .find_map(|p| Geometry::of_page(w.base.grid(), p).ok().map(|g| (p, g)))
        .expect("a page with a geometry");
    let on = Surface::Page(page.key());
    let target = geometry.slots()[0].item().clone();
    let at = |x, y| GridPt::new(x, y).expect("a point");
    let mut a = Annotations::new();
    a.add_user(AnnotationKind::Item {
        item: id(APP_ONE),
        note: Some(note("qzkNoteOne")),
        tone: Tone::Keep,
    })
    .expect("adds");
    a.add_user(AnnotationKind::Item {
        item: id("qzk.app.vanished"),
        note: Some(note("qzkNoteOrphan")),
        tone: Tone::Remove,
    })
    .expect("adds");
    a.add_user(AnnotationKind::Whole {
        on,
        note: Some(note("qzkNoteWhole")),
        tone: Tone::Move,
    })
    .expect("adds");
    a.add_user(AnnotationKind::Region {
        on,
        rect: GridRect::new(0.0, 0.0, 4.0, 2.0).expect("a rectangle"),
        note: Some(note("qzkNoteRegion")),
        tone: Tone::Note,
    })
    .expect("adds");
    let stroke = Stroke::new(
        on,
        &[at(0.1, 0.1), at(3.9, 0.1), at(3.9, 1.9), at(0.1, 1.9)],
        true,
    )
    .expect("a stroke")
    .with_note(note("qzkNoteStroke"));
    shown.add("Stroke", &stroke);
    a.add_user(AnnotationKind::Stroke(stroke)).expect("adds");
    a.add_user(AnnotationKind::Arrow {
        from: Anchor::Item(id(APP_TWO)),
        to: Anchor::Point {
            on,
            at: at(1.0, 1.0),
        },
        note: Some(note("qzkNoteArrow")),
    })
    .expect("adds");
    a.add_user(AnnotationKind::Text {
        on,
        at: at(2.0, 2.0),
        text: note("qzkNoteText"),
    })
    .expect("adds");
    a.add_assistant(
        AnnotationKind::Item {
            item: target.clone(),
            note: Some(note("qzkNoteAssistant")),
            tone: Tone::Move,
        },
        Some(ProposalId::from_bytes([7; 32])),
    )
    .expect("adds");
    shown.add("Annotations", &a);
    let first = a.iter().next().map(|(_, m)| m.id()).expect("a mark");
    let mut taken = a.clone();
    shown.add("Taken", &taken.take(first).expect("taken"));
    for l in a.layers() {
        shown.add("Layer", l);
        shown.add("Author", &l.author());
        for m in l.marks() {
            shown.add("Annotation", m);
            let kind = m.kind().expect("bound");
            shown.add("AnnotationKind", kind);
            match kind {
                AnnotationKind::Arrow { from, to, .. } => {
                    shown.add("Anchor", from);
                    shown.add("Anchor", to);
                }
                AnnotationKind::Item {
                    item,
                    note: Some(n),
                    ..
                } => {
                    shown.add("Note", n);
                    shown.add("ItemRef", &ItemRef::of(item));
                }
                _ => {}
            }
        }
    }
    assert!(matches!(
        a.layers()[2].author(),
        Author::Assistant { proposal: Some(_) }
    ));
    shown.add("Surface", &on);
    shown.add("Surface", &Surface::Dock);

    let resolution = a.resolve(&w.base);
    shown.add("Resolution", &resolution);
    assert!(!resolution.live().is_empty() && !resolution.orphans().is_empty());
    for r in resolution.live() {
        shown.add("Resolved", r);
    }
    for o in resolution.orphans() {
        shown.add("Orphan", o);
    }
    let context: AnnotationContext = a.context(&w.base, &ContextLimits::default());
    shown.add("AnnotationContext", &context);

    shown.add("Geometry", &geometry);
    for s in geometry.slots() {
        shown.add("Slot", s);
    }
    shown.add("Hit", &geometry.hit(at(0.5, 0.5)));
    shown.add("Hit", &geometry.hit(at(0.0, 32.0)));

    let phone = Udid::parse(UDID).expect("a UDID");
    let bad = Annotations::from_json("{\"version\":2,\"qzk\":[1,\"qzkText\"]}", &phone, &w.base)
        .expect_err("not a document");
    shown.add_display("DiskError", &bad);
    let future = Annotations::from_json("{\"version\":9,\"qzkNew\":1}", &phone, &w.base)
        .expect_err("a new version");
    shown.add_display("DiskError version", &future);
    shown.add_display(
        "GeometryError",
        &GeometryError::Unplaceable(tidy_core::PlaceError::PinNotOnPage(target)),
    );
    shown.add_display("AnnotError", &AnnotError::NoteTooLong);
    shown.add_display("StrokeError", &StrokeError::TooManyPoints);

    // The reveal paths still give the text, so the canaries reached what the oracle read.
    let json = context.to_json();
    for text in [APP_ONE, "qzkNoteOne", "qzkNoteText", "qzkNoteAssistant"] {
        assert!(json.contains(text), "the context shows {text}: {json}");
    }
    let stored = a.to_json(&phone, &w.base).expect("under the cap");
    assert!(stored.contains("qzkNoteStroke"));
    assert!(!stored.contains(UDID), "the stored form names no UDID");
    // On the draft, a page of the base has other content: its marks do not bind, and keep their
    // stored form, notes included.
    let unbound = Annotations::from_json(&stored, &phone, &w.draft).expect("reads");
    assert!(
        unbound.iter().any(|(_, m)| m.kind().is_none()),
        "a mark is unbound"
    );
    shown.add("Annotations unbound", &unbound);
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
    shown.add(
        "Replayed",
        &replay(&w.base, &w.draft, &w.base).expect("replays"),
    );
    shown.add("replay refused", &replay(&w.base, &w.draft, &w.legacy));
    shown.add_display(
        "ReplayRefused",
        &replay(&w.base, &w.draft, &w.legacy).expect_err("refused"),
    );
    let edited = reply(&source_value(Form::PhoneEdited));
    let (fresh, _) = Session::read(&edited, w.grid.clone(), &Looks::new()).expect("decodes");
    let merged = replay(&w.base, &w.draft, fresh.base()).expect("merges");
    assert!(
        !merged.conflicts.is_empty(),
        "the phone changed the draft's page"
    );
    shown.add("replay conflicts", &merged);
    let (mut again, _) = Session::read(&edited, w.grid.clone(), &Looks::new()).expect("decodes");
    shown.add(
        "Rebased",
        &again
            .reread_keeping_edits(&w.source, w.grid.clone())
            .expect("rebases"),
    );
    for c in &merged.conflicts {
        shown.add("Conflict", c);
        shown.add("Lost", &c.lost);
        shown.add("ConflictReason", &c.reason);
    }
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
    let sim = phone(None);
    let inv = inventory(&sim);
    shown.add("Inventory", &inv);
    let grid = metrics_grid(&sim);
    shown.add("Grid", &grid);
    shown.add("GridSource", &grid.source);
    let helpers = HelperList::new(inv.iter().map(|a| a.bundle.clone()));
    shown.add("HelperList", &helpers);
    for a in inv.iter() {
        shown.add("InstalledApp", a);
    }
    let flags = WireFlags::default();
    let validated = plan(&src, &inv, &w.draft, flags).expect("the draft is a valid write");
    shown.add("Validated", &validated);
    let udid = Udid::parse(UDID).expect("a UDID");
    shown.add_display_hiding("Udid", &udid, &udid_secrets());
    shown.add_hiding(
        "DeviceInfo",
        &DeviceInfo {
            udid: udid.clone(),
            transport: Transport::Usb,
        },
        &udid_secrets(),
    );
    let source = Source::of(&udid, &src.session);
    shown.add_hiding("Source", &source, &udid_secrets());
    let grid = Grid::default();
    shown.add_hiding(
        "WriteContext",
        &WriteContext {
            source,
            inventory: &inv,
            grid: &grid,
            flags: &flags,
        },
        &udid_secrets(),
    );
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
    let back = reply(&source_value(Form::Written));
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
    let DecodeError::DeviceSaid(detail) = &said else {
        panic!("{said:?}")
    };
    shown.add("Detail", detail);
    shown.add_display("DecodeError", &said);
    shown.add("error_envelope", &error_envelope(&envelope));
    w.looks.saw(&envelope);
    shown.add("Looks", &w.looks);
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
    let mut date = binary(&Value::Date(Date::from(UNIX_EPOCH)));
    assert_eq!(date[8], 0x33, "the root object is the date");
    let mut patched = date.to_vec();
    patched[9..17].copy_from_slice(&NON_CANONICAL_SECS.to_be_bytes());
    date = Bytes::from(patched);
    let refused = RawReply::parse(date.clone()).expect_err("not canonical");
    assert_eq!(refused, RawError::NonCanonicalDate);
    shown.add_display_hiding(
        "RawError reply non-canonical date",
        &refused,
        &date_secrets(),
    );
    let refused = RawMessage::parse(date).expect_err("not canonical");
    assert_eq!(refused, RawError::NonCanonicalDate);
    shown.add_display_hiding(
        "RawError message non-canonical date",
        &refused,
        &date_secrets(),
    );
    shown.add(
        "PngBytes",
        &PngBytes::new(&b"\x89PNG\r\n\x1a\nqzkPixelsOfAnIcon"[..]),
    );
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
    shown.add("RawMessage", &inv_error);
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

/// Hex of the bytes of `s`, as the pin book writes an id.
fn hex_of(s: &str) -> String {
    s.bytes().fold(String::new(), |mut out, b| {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The apply step on canary errors, the journal of a write of the canary reply, and a pin book
/// of the canary phone with a pin on a canary app. The texts that go to disk (a journal line, a
/// pin book) hold real values: they are checked for them, not for the mark.
#[allow(clippy::too_many_lines)] // one walk through the apply's values
fn apply_path(shown: &mut Shown, w: &World, rejection: Rejection) {
    let cfg = ApplyConfig::default();
    let said = || DeviceError::Transport(Detail::new("qzkApplyTransportSaid"));
    let udid = Udid::parse(UDID).expect("a UDID");
    let mut run = |state: ApplyState, events: Vec<Event>| {
        let mut state = state;
        for event in events {
            shown.add("Event", &event);
            if let Event::Looked(l) = &event {
                shown.add("Looked", l);
                if let Err(r) = &l.plan {
                    shown.add("AbortReason", r);
                }
            }
            if let Event::Identity(i) | Event::Reopened(i) = &event {
                shown.add("Identity", i);
            }
            if let Event::ReadBack(seen) = &event {
                shown.add("Seen", seen);
            }
            let (next, effect) = step(state, event, &cfg);
            shown.add("ApplyState", &next);
            shown.add("Effect", &effect);
            state = next;
        }
        let ApplyState::Done(o) = state else {
            panic!("the run did not end: {state:?}")
        };
        shown.add("Outcome", &o);
        o
    };
    let refused = run(
        ApplyState::Locking,
        vec![
            Event::Lock(Lock::Taken),
            Event::Identity(Identity::Same),
            Event::Looked(Looked {
                already: false,
                drift: false,
                plan: Err(AbortReason::Rejected(rejection)),
            }),
            Event::Released,
            Event::Start,
        ],
    );
    assert!(matches!(
        refused,
        Outcome::Aborted(AbortReason::Rejected(_))
    ));
    let unknown = run(
        ApplyState::Approved,
        vec![
            Event::Start,
            Event::Lock(Lock::Taken),
            Event::Identity(Identity::Failed(said())),
            Event::Released,
            Event::Start,
        ],
    );
    assert!(matches!(unknown, Outcome::Aborted(AbortReason::Device(_))));
    let plan = Plan {
        pins: PinChange::WithLayout,
        kind: WriteKind::Apply,
        limits: vec![tidy_core::Unverifiable::HiddenPages],
    };
    let changed = run(
        ApplyState::Looking,
        vec![
            Event::Looked(Looked {
                already: false,
                drift: false,
                plan: Ok(plan),
            }),
            Event::BackupSaved(Ok(())),
            Event::Journaled(Ok(())),
            Event::PinsSaved(Ok(())),
            Event::Sent(Sent::Uncertain),
            Event::Reopened(Identity::Failed(said())),
            Event::Reopened(Identity::Same),
            Event::ReadBack(Seen::Unreadable),
            Event::ReadBack(Seen::Mismatch),
            Event::ReadBack(Seen::Unchanged),
            Event::ReadBack(Seen::Unchanged),
            Event::ReadBack(Seen::Unchanged),
            Event::ReadBack(Seen::Unchanged),
            // A failed read in the window: the journal stays open, no end line.
            Event::Released,
            Event::Start,
        ],
    );
    let Outcome::Failed(kind) = &changed else {
        panic!("{changed:?}")
    };
    shown.add("FailKind", kind);
    shown.add_display("Storage", &Storage("journal"));

    // The journal of a write of the canary reply: ids and hashes only.
    let before = w.source.content_digest();
    let target = reply(&source_value(Form::Written)).content_digest();
    let intent = Record::Intent {
        kind: WriteKind::Apply,
        source: None,
        backup: BackupId::parse("icon-state-000000000001000.plist").expect("a backup id"),
        payload: [7; 32],
        before,
        target,
        grid: w.grid.digest(),
        pins_only: false,
        limits: vec![tidy_core::Unverifiable::HiddenPages],
        settle: cfg.settle_policy(),
    };
    shown.add("Record", &intent);
    let line = intent.encode();
    assert!(line.contains(&before.to_hex()) && line.contains(&target.to_hex()));
    assert_eq!(decode_journal(line.as_bytes()), Ok(vec![intent.clone()]));
    shown.add_display(
        "JournalError",
        &decode_journal(b"qzk not a journal\n").expect_err("not a journal"),
    );
    shown.add_display(
        "JournalError",
        &tidy_core::JournalError::UnsupportedVersion(4),
    );
    shown.add_display(
        "BadBackupId",
        &BackupId::parse("qzk/phone").expect_err("not a file name"),
    );
    // The offer lifecycle: ids and hashes only.
    let seen = tidy_core::PhoneRead {
        content: target,
        grid: w.grid.digest(),
    };
    let changed = [intent.clone(), Record::Changed { seen }];
    let state = tidy_core::OfferState::of(&changed);
    shown.add("OfferState", &state);
    let offer = state.open().expect("an open offer").clone();
    shown.add("Offer", &offer);
    shown.add("OfferKey", &offer.key);
    let event = tidy_core::OfferEvent::Restore {
        key: offer.key,
        phone: Some(tidy_core::PhoneRead {
            content: before,
            ..seen
        }),
    };
    shown.add("OfferEvent", &event);
    let drift = tidy_core::offer::next(&state, event).expect_err("the phone changed");
    shown.add_display("Refusal", &drift);
    let kept = tidy_core::offer::next(&state, tidy_core::OfferEvent::Keep { key: offer.key })
        .expect("an open offer is kept");
    shown.add("Next", &kept);
    let line = kept.record.expect("a decision line").encode();
    assert!(line.contains(&target.to_hex()), "{line}");
    let source = tidy_core::OfferSource {
        apply: tidy_core::ApplyId::parse("apply-1").expect("an apply id"),
        key: offer.key,
    };
    shown.add("OfferSource", &source);
    let restore = Record::Intent {
        kind: WriteKind::Restore,
        source: Some(source.clone()),
        backup: BackupId::parse("icon-state-000000000002000.plist").expect("a backup id"),
        payload: [8; 32],
        before: target,
        target: before,
        grid: w.grid.digest(),
        pins_only: false,
        limits: Vec::new(),
        settle: cfg.settle_policy(),
    };
    let restoring = tidy_core::OfferState::of(&[restore]);
    shown.add("OfferState", &restoring);
    let restored = tidy_core::OfferEvent::End {
        ended: tidy_core::Ended::Restored,
        seen: None,
    };
    let ending = tidy_core::offer::next(&restoring, restored).expect("a Restore fixes its end");
    shown.add("OfferState", &ending.state);
    let landed = tidy_core::offer::next(&ending.state, restored).expect("a Restore ends");
    shown.add("Cause", &landed.cause.expect("it closes its offer"));
    shown.add_display(
        "BadApplyId",
        &tidy_core::ApplyId::parse("qzk/apply").expect_err("not an apply id"),
    );
    let open = pending(&[intent]).expect("an open intent");
    shown.add("Pending", &open);
    shown.add("SettlePolicy", &open.settle);
    let read = PhoneRead {
        content: target,
        grid: w.grid.digest(),
    };
    shown.add("PhoneRead", &read);
    let window = vec![Readback::Read(read); usize::from(cfg.readbacks)];
    shown.add("Readback", &window[0]);
    shown.add("Readback", &Readback::Unreadable);
    let seen = Observed::Phone(window);
    shown.add("Observed", &seen);
    let (closed, _) = reconcile(&open, &seen);
    assert!(matches!(closed, Outcome::Verified { .. }), "{closed:?}");
    shown.add("Outcome", &closed);

    // A pin book of the canary phone with a pin on a canary app.
    let pinned = [APP_ONE, APP_THREE, APP_FOUR, APP_FIVE]
        .iter()
        .find_map(|a| w.base.pin(&id(a), Cell::new(9).expect("a cell")).ok())
        .expect("an app on a page");
    let mut book = PinBook::new(udid.clone());
    book.settle(&pinned, true);
    assert!(book.settled(&pinned));
    shown.add_hiding("PinBook", &book, &udid_secrets());
    let text = book.encode();
    assert!(text.contains(UDID), "the pin book names its phone");
    assert!(
        [APP_ONE, APP_THREE, APP_FOUR, APP_FIVE]
            .iter()
            .any(|a| text.contains(&hex_of(a))),
        "the pin book holds the real id"
    );
    assert_eq!(PinBook::decode(&udid, &text), Ok(book.clone()));
    let back = book.reattach(&pinned);
    assert!(!back.is_empty(), "the pinned page gets its pins back");
    shown.add_hiding("PagePins reattach", &back, &udid_secrets());
    shown.add_display(
        "PinBookError",
        &PinBook::decode(&udid, "qzk not a pin book\n").expect_err("corrupt"),
    );
    shown.add_display(
        "PinBookError",
        &tidy_core::PinBookError::UnsupportedVersion(1),
    );
}

#[test]
fn no_debug_or_display_text_of_core_shows_text_of_the_phone() {
    let mut shown = Shown::default();
    let mut w = decode_and_edit(&mut shown);
    let (changes, names) = change_list(&mut shown, &w);
    let rejection = write_path(&mut shown, &w);
    let verdict = readback(&mut shown, &mut w);
    let said = error_paths(&mut shown, &mut w);
    apply_path(&mut shown, &w, rejection.clone());
    annotation_path(&mut shown, &w);

    shown.assert_clean();
    shown.assert_every_type_checked(&core_api());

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
    // The canaries of the optional fields reached the values the oracle read.
    assert!(matches!(
        default_folder_name(&w.base),
        FolderName::Default { default_display_name: Some(n) } if n.reveal() == DEFAULT_FOLDER
    ));
    let WidgetKey::Stack { unique, elements } = stack_key(&w.base) else {
        unreachable!()
    };
    assert_eq!(unique.expect("the stack's id").reveal(), STACK_UNIQUE);
    for (e, n) in elements.iter().zip(["A", "B"]) {
        let display = e.display.as_ref().expect("the element's display id");
        assert_eq!(display.as_str(), format!("qzkElemDisplay{n}"));
    }
    let Tile::Widget(widget) = &w.base.pages()[1].tiles()[0] else {
        panic!("a widget")
    };
    assert!(matches!(
        widget.body(),
        WidgetBody::Single { unique: Some(u), .. } if u.reveal() == "qzkWidgetUnique"
    ));
}
