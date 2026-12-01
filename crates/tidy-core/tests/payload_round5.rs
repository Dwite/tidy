//! Regression tests for the fifth review of the write path (PR 11). Each fails on a8304c3: a
//! payload the self-check accepted read back changed on a sim profile, or the write path
//! allocated past the write limit before it refused. Finding 2 is a documented limit instead:
//! its test pins the sim's behaviour per profile. All ids are fake.

#[path = "common/sim_kit.rs"]
mod sim_kit;

use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use sim_kit::{Read, inventory, plan, read, send, uuids};
use tidy_core::item::WIDGET_KEYS_REWRITTEN;
use tidy_core::{
    Cell, DisplayId, Grid, ItemId, KeepRule, RawDict, RawReply, Session, Violation, WireFlags,
    build_payload,
};
use tidy_sim::fixture::gapped_page;
use tidy_sim::{App, Icon, Quirks, SbState, SetOutcome, SimDevice};

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn dict(pairs: Vec<(&str, Value)>) -> Value {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.insert(k.to_owned(), v);
    }
    Value::Dictionary(d)
}

fn app(id: &str) -> Value {
    dict(vec![
        ("bundleIdentifier", s(id)),
        ("displayIdentifier", s(id)),
    ])
}

/// A read of `[dock, page, ...]`, sent as a binary plist like a phone's.
fn read_of(pages: Vec<Vec<Value>>) -> Read {
    let mut lists = vec![Value::Array(vec![])];
    lists.extend(pages.into_iter().map(Value::Array));
    let mut out = Vec::new();
    Value::Array(lists).to_writer_binary(&mut out).unwrap();
    let reply = RawReply::parse(Bytes::from(out)).unwrap();
    let session = Session::read(&reply, Arc::new(Grid::default()), &tidy_core::Looks::new())
        .unwrap()
        .0;
    Read { reply, session }
}

/// A sim phone with these User apps installed and nothing on the screen.
fn phone_with(apps: &[&str], quirks: Quirks) -> SimDevice {
    let mut state = SbState::empty();
    for id in apps {
        state.install(App::user(id, "Fake"));
    }
    SimDevice::new(state, quirks)
}

fn frame(state: &Value) -> Bytes {
    tidy_core::frame_set_icon_state(state, tidy_core::PlistFormat::Xml).unwrap()
}

fn violations(src: &Read, inv: &tidy_core::Inventory) -> Vec<Violation> {
    plan(src, inv, src.layout(), WireFlags::default())
        .err()
        .map(tidy_core::Rejection::into_violations)
        .unwrap_or_default()
}

// ---- 1: an opaque item never carries a key the phone rewrites ----------------------------------

fn member(u: &str) -> Value {
    dict(vec![("uniqueIdentifier", s(u))])
}

/// A widget-like item core cannot model (`elementType: futureSingle`), with `extra` keys.
fn future(extra: Vec<(&str, Value)>) -> Value {
    let mut pairs = vec![
        (
            "displayIdentifier",
            s("6F1C0000-0000-4000-8000-0000000000F1"),
        ),
        ("elementType", s("futureSingle")),
        ("gridSize", s("small")),
    ];
    pairs.extend(extra);
    dict(pairs)
}

/// The first widget-like item of page 1 after the sim took `[[], [item], [x.one]]` as a write.
fn written_back(item: &Value, quirks: Quirks) -> Dictionary {
    let mut dev = phone_with(&["x.one"], quirks);
    let state = Value::Array(vec![
        Value::Array(vec![]),
        Value::Array(vec![item.clone()]),
        Value::Array(vec![app("x.one")]),
    ]);
    assert!(matches!(
        dev.set_icon_state(&frame(&state)).outcome,
        SetOutcome::Applied(_)
    ));
    let back = Value::from_reader(std::io::Cursor::new(dev.get_icon_state())).unwrap();
    back.as_array().unwrap()[1].as_array().unwrap()[0]
        .as_dictionary()
        .unwrap()
        .clone()
}

/// Finding 1a: a lone `futureSingle` item with `uniqueIdentifier` = selection passed, and every
/// profile read it back without `uniqueIdentifier`, with no note. It is refused now.
#[test]
fn r5_f1a_an_opaque_single_with_a_settings_id_is_refused() {
    let item = future(vec![
        ("uniqueIdentifier", s("x.cfg")),
        ("userSelectedElementIdentifier", s("x.cfg")),
    ]);
    for (name, quirks) in Quirks::profiles() {
        let back = written_back(&item, quirks);
        assert_ne!(Some(&back), item.as_dictionary(), "{name}: the hazard");
    }
    let src = read_of(vec![vec![item], vec![app("x.one")]]);
    let dev = phone_with(&["x.one"], Quirks::ios27_2());
    let v = violations(&src, &inventory(&dev));
    assert!(
        v.iter().any(|x| matches!(
            x,
            Violation::NotKept {
                rule: KeepRule::OpaqueRewritten,
                ..
            }
        )),
        "{v:?}"
    );
}

/// Finding 1b: a lone opaque stack with a selection passed, and both 27.x profiles dropped the
/// selection with no warning (a modeled stack gets `StackSelectionMayReset`). It is refused now.
#[test]
fn r5_f1b_an_opaque_stack_with_a_selection_is_refused() {
    let item = future(vec![
        (
            "elements",
            Value::Array(vec![member("x.e1"), member("x.e2")]),
        ),
        ("userSelectedElementIdentifier", s("x.e1")),
    ]);
    let back = written_back(&item, Quirks::ios27_2());
    assert!(
        !back.contains_key("userSelectedElementIdentifier"),
        "the hazard"
    );
    let src = read_of(vec![vec![item], vec![app("x.one")]]);
    let dev = phone_with(&["x.one"], Quirks::ios27_2());
    let v = violations(&src, &inventory(&dev));
    assert!(
        v.iter().any(|x| matches!(
            x,
            Violation::NotKept {
                rule: KeepRule::OpaqueRewritten,
                ..
            }
        )),
        "{v:?}"
    );
}

/// How the sim classes a widget-like item: a stack has an `elements` array.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Class {
    Single,
    Stack,
}

/// What a write does to one settings key.
#[derive(Clone, Copy, Debug)]
enum Rewrite {
    /// Reads back with the value sent (its place among the keys may change).
    Kept,
    /// Reads back absent.
    Dropped,
    /// `userSelectedElementIdentifier` reads back as the `uniqueIdentifier` sent; without one,
    /// as the selection sent (`Kept`), or absent with no selection.
    FromUniqueElseKept,
    /// As `FromUniqueElseKept`, except a selection without `uniqueIdentifier` reads back as a
    /// new id the phone made (P12).
    FromUniqueElseNew,
}

/// The expected rewrite per (class, profile), for `uniqueIdentifier` and
/// `userSelectedElementIdentifier`. Every other key, top level and nested, reads back
/// byte-equal. `tidy-sim` `apply.rs` `parse_widget` and `device.rs` `icon_value` are the
/// source; a sim change on any row fails the test below.
const REWRITES: [(Class, &str, Rewrite, Rewrite); 8] = [
    (
        Class::Single,
        "ios26_6",
        Rewrite::Dropped,
        Rewrite::FromUniqueElseNew,
    ),
    (
        Class::Single,
        "ios27_0",
        Rewrite::Dropped,
        Rewrite::FromUniqueElseNew,
    ),
    (
        Class::Single,
        "ios27_2",
        Rewrite::Dropped,
        Rewrite::FromUniqueElseNew,
    ),
    (
        Class::Single,
        "ideal",
        Rewrite::Dropped,
        Rewrite::FromUniqueElseKept,
    ),
    (Class::Stack, "ios26_6", Rewrite::Kept, Rewrite::Kept),
    (Class::Stack, "ios27_0", Rewrite::Kept, Rewrite::Dropped),
    (Class::Stack, "ios27_2", Rewrite::Kept, Rewrite::Dropped),
    (Class::Stack, "ideal", Rewrite::Kept, Rewrite::Kept),
];

/// The `userSelectedElementIdentifier` a write reads back with.
#[derive(Debug)]
enum Want<'a> {
    Is(&'a str),
    /// A string the write did not carry.
    New,
}

const UNIQUE: &str = "uniqueIdentifier";
const SELECTED: &str = "userSelectedElementIdentifier";

/// Check `back` against `item` sent on `profile`, per [`REWRITES`]. Returns the settings keys
/// whose value changed.
fn check_rewrite(item: &Dictionary, back: &Dictionary, profile: &str) -> BTreeSet<&'static str> {
    let class = if item.get("elements").and_then(Value::as_array).is_some() {
        Class::Stack
    } else {
        Class::Single
    };
    let &(_, _, unique_rule, selected_rule) = REWRITES
        .iter()
        .find(|r| r.0 == class && r.1 == profile)
        .unwrap_or_else(|| panic!("no row for {class:?} on {profile}"));
    let sent = |k: &str| item.get(k).and_then(Value::as_string);
    let want_unique = match unique_rule {
        Rewrite::Kept => sent(UNIQUE),
        _ => None,
    };
    let want_selected = match (selected_rule, sent(UNIQUE), sent(SELECTED)) {
        (Rewrite::Kept, _, sel) => sel.map(Want::Is),
        (Rewrite::Dropped, _, _) | (_, None, None) => None,
        (Rewrite::FromUniqueElseKept | Rewrite::FromUniqueElseNew, Some(u), _) => Some(Want::Is(u)),
        (Rewrite::FromUniqueElseKept, None, Some(sel)) => Some(Want::Is(sel)),
        (Rewrite::FromUniqueElseNew, None, Some(_)) => Some(Want::New),
    };
    let got = |k: &str| {
        back.get(k)
            .map(|v| v.as_string().unwrap_or_else(|| panic!("{k}: {v:?}")))
    };
    assert_eq!(got(UNIQUE), want_unique, "{profile}: {UNIQUE} of {item:?}");
    match (want_selected, got(SELECTED)) {
        (Some(Want::New), Some(g)) => assert!(
            !g.is_empty() && Some(g) != sent(SELECTED) && Some(g) != sent(UNIQUE),
            "{profile}: {SELECTED} {g:?} of {item:?} is not a new id"
        ),
        (Some(Want::Is(w)), Some(g)) if w == g => {}
        (None, None) => {}
        (want, g) => panic!("{profile}: {SELECTED} is {g:?}, want {want:?}, of {item:?}"),
    }
    // Every other key: the same set, each value byte-equal (`same_repr`: nested key order,
    // reals by bit pattern, dates and data exact). The top-level order is the sim's.
    let rest = |d: &Dictionary| {
        let mut keys: Vec<&String> = d
            .keys()
            .filter(|k| *k != UNIQUE && *k != SELECTED)
            .collect();
        keys.sort();
        let mut out = Dictionary::new();
        for k in keys {
            out.insert(k.clone(), d[k.as_str()].clone());
        }
        RawDict::new(out)
    };
    assert!(
        rest(item).same_repr(&rest(back)),
        "{profile}: a key other than the settings keys changed:\n sent {item:?}\n back {back:?}"
    );
    [UNIQUE, SELECTED]
        .into_iter()
        .filter(|k| item.get(k) != back.get(k))
        .collect()
}

/// One full widget element of a stack (design doc §3.7, §8 fingerprint), with the nested
/// data, date, number and unknown keys a read may carry inside an element.
fn element(u: &str) -> Value {
    dict(vec![
        ("uniqueIdentifier", s(u)),
        ("bundleIdentifier", s("x.app.ext")),
        ("containerBundleIdentifier", s("x.app")),
        ("widgetIdentifier", s("x.kind")),
        ("displayIdentifier", s(u)),
        ("iconData", Value::Data(vec![0x89, 0x50, 0x4e, 0x47, 0x0d])),
        ("iconModDate", Value::Date(whole_second_date())),
        ("x-real", Value::Real(2.5)),
        (
            "x-nested",
            dict(vec![
                ("b", Value::Boolean(true)),
                ("a", Value::Array(vec![s("x"), Value::Integer(3.into())])),
            ]),
        ),
    ])
}

fn whole_second_date() -> plist::Date {
    plist::Date::from(
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
    )
}

/// Every key the design doc names on a widget-like item besides the shape and settings keys
/// (§3.6, §6: "every existing item dictionary with every key"): P38's `iconLists`, the
/// extension and container ids, the kind, the dates, data and names a read carries.
fn native(iconlists: Value) -> Vec<(&'static str, Value)> {
    let date = whole_second_date();
    vec![
        ("iconLists", iconlists),
        ("bundleIdentifier", s("x.app.ext")),
        ("containerBundleIdentifier", s("x.app")),
        ("widgetIdentifier", s("x.kind")),
        ("defaultDisplayName", s("Fake")),
        ("bundleVersion", s("1")),
        ("iconModDate", Value::Date(date)),
        ("iconData", Value::Data(vec![0x89, 0x50, 0x4e, 0x47])),
    ]
}

/// Finding 1, the table: core's list of rewritten keys is the sim's. Every widget-like shape
/// the sim knows (single, stack, `iconType: custom`, an unknown `elementType`), bare and as a
/// native dictionary with every key the design doc names (round 6, finding 3: P38's
/// `iconLists`, empty or with an empty page, included), with each combination of the settings
/// keys and keys the sim does not know, goes through a write on every profile. Round 7,
/// finding 3: the two settings keys read back exactly as [`REWRITES`] says for the item's class
/// and the profile, and every other key, nested ones included, reads back byte-equal. The keys
/// the table rewrites are [`WIDGET_KEYS_REWRITTEN`], no more and no fewer.
#[test]
fn r5_f1_the_sim_rewrites_only_the_keys_core_lists() {
    let stack = || Value::Array(vec![element("x.e1"), element("x.e2")]);
    let empty = || Value::Array(vec![]);
    let empty_page = || Value::Array(vec![Value::Array(vec![])]);
    let with = |mut shape: Vec<(&'static str, Value)>, iconlists: Value| {
        shape.extend(native(iconlists));
        shape
    };
    let mut shapes: Vec<Vec<(&str, Value)>> = vec![
        vec![("elementType", s("widget"))],
        vec![("elementType", s("futureSingle"))],
        vec![("elementType", s("appPredictions"))],
        vec![("iconType", s("custom"))],
        vec![
            ("elementType", s("widget")),
            (
                "elements",
                Value::Array(vec![member("x.e1"), member("x.e2")]),
            ),
        ],
        vec![
            ("elementType", s("futureStack")),
            (
                "elements",
                Value::Array(vec![member("x.e1"), member("x.e2")]),
            ),
        ],
    ];
    for iconlists in [empty(), empty_page()] {
        shapes.extend([
            with(
                vec![("elementType", s("widget")), ("iconType", s("custom"))],
                iconlists.clone(),
            ),
            with(
                vec![("iconType", s("custom")), ("elements", stack())],
                iconlists.clone(),
            ),
            with(
                vec![("elementType", s("appPredictions"))],
                iconlists.clone(),
            ),
            with(vec![("elementType", s("futureSingle"))], iconlists.clone()),
            with(
                vec![("elementType", s("futureStack")), ("elements", stack())],
                iconlists,
            ),
        ]);
    }
    let settings: Vec<Vec<(&str, Value)>> = vec![
        vec![],
        vec![("uniqueIdentifier", s("x.e1"))],
        vec![("userSelectedElementIdentifier", s("x.e1"))],
        vec![
            ("uniqueIdentifier", s("x.e1")),
            ("userSelectedElementIdentifier", s("x.e1")),
        ],
        vec![
            ("uniqueIdentifier", s("x.cfg")),
            ("userSelectedElementIdentifier", s("x.e2")),
        ],
    ];
    let mut seen_rewrite = BTreeSet::new();
    for shape in &shapes {
        for keys in &settings {
            let mut pairs = vec![
                (
                    "displayIdentifier",
                    s("6F1C0000-0000-4000-8000-0000000000F2"),
                ),
                ("gridSize", s("small")),
                ("x-unknown", s("kept")),
                ("x-number", Value::Integer(7.into())),
            ];
            pairs.extend(shape.iter().cloned());
            pairs.extend(keys.iter().cloned());
            let item = dict(pairs);
            for (name, quirks) in Quirks::profiles() {
                let back = written_back(&item, quirks);
                seen_rewrite.extend(check_rewrite(item.as_dictionary().unwrap(), &back, name));
            }
        }
    }
    // Each listed key is one the sim does rewrite: the table is not wider than the evidence.
    let listed: BTreeSet<&str> = WIDGET_KEYS_REWRITTEN.into();
    assert_eq!(seen_rewrite, listed);
}

// ---- 2: a pin the phone holds and the draft drops (documented limit) ---------------------------

/// Finding 2, kept as a documented limit (user decision 2026-12-01: writes carry only the
/// draft's pins). The phone holds `x.b` pinned at cell 8; a read shows neither the pin nor the
/// gap (P18). The draft pins it at 8, then unpins it: the target is two apps, unpinned. The
/// page goes out without pins. The iOS profiles close the gap (`[0, 1]`); the `ideal` profile
/// keeps the pin the payload no longer carries (`[0, 8]`). The readback order is the target on
/// every profile, so the readback cannot tell. See the self-check module docs.
///
/// This pins the sim's behaviour per profile: a change in it fails here.
#[test]
fn r5_f2_a_dropped_pin_lands_per_profile_as_documented() {
    for (name, quirks) in Quirks::profiles() {
        let mut state = SbState::empty();
        for id in ["x.a", "x.b"] {
            state.install(App::user(id, "Fake"));
        }
        let page = gapped_page(
            &mut state,
            vec![Icon::app("x.a"), Icon::app("x.b")],
            &[0, 8],
        );
        state.pages = vec![page];
        let mut dev = SimDevice::new(state, quirks);
        let src = read(&mut dev);
        let inv = inventory(&dev);
        let mut session = Session::read(
            &src.reply,
            Arc::new(Grid::default()),
            &tidy_core::Looks::new(),
        )
        .unwrap()
        .0;
        let b = ItemId::Display(DisplayId::parse("x.b").unwrap());
        session.pin(&b, Cell::new(8).unwrap()).unwrap();
        session.unpin(&b).unwrap();
        let v = plan(&src, &inv, session.layout(), WireFlags::default()).unwrap();
        let built = build_payload(&v, &inv, &mut uuids()).unwrap();
        let wire = built.state().as_dictionary().unwrap();
        assert!(!wire.contains_key("listMetadata"), "{name}");
        send(&mut dev, &built);
        let cells: Vec<(String, u8)> = dev.state().pages[0]
            .slots
            .iter()
            .map(|s| (s.icon.id.clone(), s.cell))
            .collect();
        let b_at = if name == "ideal" { 8 } else { 1 };
        assert_eq!(
            cells,
            [("x.a".to_owned(), 0), ("x.b".to_owned(), b_at)],
            "{name}"
        );
        let back = read(&mut dev);
        let order: Vec<ItemId> = back.layout().pages()[0]
            .tiles()
            .iter()
            .map(tidy_core::Tile::id)
            .collect();
        assert_eq!(
            order,
            session.layout().pages()[0]
                .tiles()
                .iter()
                .map(tidy_core::Tile::id)
                .collect::<Vec<_>>(),
            "{name}"
        );
    }
}
