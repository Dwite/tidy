//! G17 for tidy-app: no `Debug` text of the editor's data shows an app name, a folder name or a
//! label. The oracle is a substring search for a mark that every private string below holds.
//!
//! The type registry (`tidy-core/tests/common/registry.rs`) reads this crate's sources: every
//! public type must be the outermost type of a row here, or be in [`SAFE`] with the reason it
//! cannot print text of the phone. What the window draws is private text on purpose: a person
//! asked to see it. Only `Debug` and `Display`, which logs and panics reach, are checked.

#[path = "../../tidy-core/tests/common/registry.rs"]
mod registry;

use std::fmt::Debug;

use tidy_app::art::IconArt;
use tidy_app::changes::{ChangeKind, ChangeLine};
use tidy_app::geo::Rect;
use tidy_app::state::Tidy;
use tidy_app::view::world::{Body, Layer, Panel, Slot, World};
use tidy_core::{DisplayId, FolderKey, ItemId, Shape, Tile};

/// Every private string holds this.
const MARK: &str = "qzk";

const COVERED: &[&str] = &[
    "Body Folder",
    "Body Icon",
    "Body Widget",
    "ChangeLine",
    "IconArt",
    "Panel",
    "Slot",
    "World",
];

/// Public types of tidy-app that no row formats, and why none can print text of the phone.
const SAFE: &[(&str, &str)] = &[
    (
        "Aim",
        "holds a Target, a core Layout and a Refusal: core's types print no text (its own canary)",
    ),
    ("Applied", "no Debug and no Display"),
    ("Backend", "no Debug and no Display"),
    ("Carry", "no Debug and no Display"),
    ("ChangeKind", "a fieldless enum"),
    ("Checked", "no Debug and no Display"),
    ("Closed", "no Debug and no Display"),
    ("KeepError", "fixed words, no field"),
    ("Pace", "a fieldless enum"),
    ("Reconciled", "no Debug and no Display"),
    ("DemoPhone", "no Debug and no Display"),
    ("EngineHandle", "no Debug and no Display"),
    ("Event", "no Debug and no Display"),
    ("Finish", "no Debug and no Display"),
    ("Frame", "numbers, a Rect and a count: no text"),
    (
        "Hover",
        "a zone, a time and a flag: the zone holds an ItemId, which prints no text",
    ),
    ("IconCache", "no Debug and no Display"),
    ("Job", "a fieldless enum"),
    (
        "Account",
        "a fieldless enum and an AuthError, whose Display and Debug show a kind only",
    ),
    ("Assistant", "no Debug and no Display"),
    ("ChatLink", "no Debug and no Display"),
    ("ChatPanel", "no Debug and no Display"),
    ("ChatSetup", "no Debug and no Display"),
    ("DecideJob", "no Debug and no Display"),
    ("Decided", "no Debug and no Display"),
    ("DenyJob", "no Debug and no Display"),
    ("LinkEvent", "no Debug and no Display"),
    (
        "Message",
        "no Debug and no Display: it holds the conversation",
    ),
    ("Polled", "no Debug and no Display"),
    ("Ran", "no Debug and no Display"),
    (
        "Refused",
        "engine::Refused has no Debug and no Display; marks::Refused is a fieldless enum",
    ),
    ("RequestReview", "no Debug and no Display"),
    (
        "ToolRow",
        "no Debug and no Display: it holds tidy's change lines",
    ),
    (
        "ToolStatus",
        "fixed words of a ToolError, whose Display shows a kind only",
    ),
    ("Layer", "a fieldless enum"),
    ("LoadError", "fixed words, no field"),
    ("Loaded", "no Debug and no Display"),
    ("Notice", "no Debug and no Display"),
    ("Rect", "four numbers"),
    ("Refreshed", "no Debug and no Display"),
    ("Refusal", "a fieldless enum"),
    ("Restored", "no Debug and no Display"),
    ("Review", "no Debug and no Display"),
    ("Problem", "no Debug and no Display"),
    ("RestoreJob", "no Debug and no Display"),
    ("ApplyJob", "no Debug and no Display"),
    ("Scene", "holds a core Layout and numbers"),
    ("Sheet", "no Debug and no Display"),
    ("Spot", "indexes, a cell number, a flag and a side: no text"),
    ("Stage", "a fieldless enum with a read count"),
    (
        "Target",
        "holds ids of core, which print no text, and indexes",
    ),
    ("Theme", "colours only"),
    ("Tidy", "no Debug and no Display"),
    ("Verdict", "a fieldless enum"),
    ("Latest", "a fieldless enum"),
    (
        "SendRecord",
        "two PhoneReads (digests, whose Debug shows hex only), fieldless parts and field names",
    ),
    ("Work", "a stage and a flag"),
    ("Unwritten", "a fixed field name of the sim"),
    ("Zone", "an ItemId, which prints no text, or a side"),
    (
        "AppNames",
        "an alias of a map to core's PrivateText, whose Debug shows a length; no type here derives Debug over it",
    ),
];

/// The marks (O§10): ids, tones, counts and fixed words. A mark's own text (a note, a text mark)
/// never reaches a `Debug`: `Form::Text` holds a core `Note`, which shows a length.
const MARKS_SAFE: &[(&str, &str)] = &[
    (
        "Canvas",
        "holds a core Layout, a page number and a Rect: core's types print no text",
    ),
    (
        "Figure",
        "ids, a voice, a tone, a Form and a label of fixed words (kind and tone, never an app)",
    ),
    (
        "Form",
        "numbers and points; its Text variant holds a core Note, which prints a length only",
    ),
    ("Marks", "no Debug and no Display"),
    ("Row", "ids, a voice, a tone, counts and fixed words"),
    ("Tool", "a fieldless enum"),
    ("Voice", "a fieldless enum"),
];

const RAW_VARIANTS: &[(&str, &str)] = &[
    (
        "LinkEvent::SignInUrl",
        "the type has no Debug and no Display",
    ),
    ("Message::Assistant", "the type has no Debug and no Display"),
    ("Message::User", "the type has no Debug and no Display"),
    (
        "ToolStatus::Refused",
        "the words of a ToolError's Display: a kind, never a field",
    ),
];
const INTERNAL_DEBUG: &[(&str, &str)] = &[(
    "Kind",
    "what a Frame is drawn on: a fieldless variant or a Rect of numbers",
)];

fn a_folder_key() -> FolderKey {
    Tidy::demo().draft().pages()[0]
        .tiles()
        .iter()
        .find_map(|t| match t {
            Tile::Folder(f) => Some(f.key()),
            _ => None,
        })
        .expect("a folder on page 1")
}

fn mark_id() -> ItemId {
    ItemId::Display(DisplayId::parse(&format!("{MARK}.app")).expect("an id"))
}

fn art() -> IconArt {
    IconArt::new(&format!("{MARK}.key"), &format!("{MARK} Label"))
}

fn slot(body: Body) -> Slot {
    Slot {
        layer: Layer::Screen,
        key: format!("tile-{MARK}"),
        id: mark_id(),
        rect: Rect::new(1.0, 2.0, 3.0, 4.0),
        body,
        label: format!("{MARK} label"),
        captioned: true,
        grab: None,
        held: false,
        merge: false,
    }
}

fn rows() -> Vec<(&'static str, String, String)> {
    let mut out = Vec::new();
    let mut add = |what: &'static str, v: &dyn Debug| {
        out.push((what, "{:?}".to_owned(), format!("{v:?}")));
        out.push((what, "{:#?}".to_owned(), format!("{v:#?}")));
    };
    let icon = Body::Icon {
        art: art(),
        faded: false,
    };
    add("Body Icon", &icon);
    add("Body Folder", &Body::Folder { minis: vec![art()] });
    add(
        "Body Widget",
        &Body::Widget {
            art: art(),
            shape: Shape::W2x2,
            stack: false,
        },
    );
    add(
        "ChangeLine",
        &ChangeLine {
            kind: ChangeKind::Move,
            text: format!("Move \u{201c}{MARK}\u{201d} to position 1 on Page 2"),
            detail: Some(format!("From {MARK} position 1 on Page 1")),
            item: Some(mark_id()),
        },
    );
    add("IconArt", &art());
    let panel = Panel {
        key: a_folder_key(),
        rect: Rect::default(),
        title: format!("{MARK} folder"),
        faded: false,
    };
    add("Panel", &panel);
    add("Slot", &slot(icon.clone()));
    add(
        "World",
        &World {
            slots: vec![slot(icon)],
            panel: Some(panel),
            ..World::default()
        },
    );
    out
}

#[test]
fn no_debug_text_shows_a_name() {
    let rows = rows();
    for (what, format, text) in &rows {
        assert!(
            !text.to_ascii_lowercase().contains(MARK),
            "{what} {format} shows the mark: {text}"
        );
    }
    let covered: std::collections::BTreeSet<&str> = rows.iter().map(|r| r.0).collect();
    let expected: std::collections::BTreeSet<&str> = COVERED.iter().copied().collect();
    assert_eq!(
        covered, expected,
        "the table must hold exactly the named entries"
    );
}

#[test]
fn every_public_type_is_formatted_or_named_safe() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let api = registry::scan(&src, &[]);
    let formatted: Vec<(String, &'static str)> = rows()
        .iter()
        .flat_map(|(what, _, _)| {
            let ty = what.split(' ').next().unwrap_or(what).to_owned();
            [(ty.clone(), "{:?}"), (ty, "{:#?}")]
        })
        .collect();
    registry::check(&api, &formatted, &[SAFE, MARKS_SAFE].concat(), &[]);
    registry::check_raw_variants(&api, RAW_VARIANTS);
    registry::check_internal_debug(&api, INTERNAL_DEBUG);
}
