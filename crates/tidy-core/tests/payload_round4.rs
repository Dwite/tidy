//! Regression tests for the fourth review of the write path (PR 11). Each fails on 96c6de9: a
//! payload the self-check accepted read back changed on a sim profile, or would change on a
//! phone that does not do what the sim assumes. All ids are fake.

#[path = "common/sim_kit.rs"]
mod sim_kit;

use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use sim_kit::{Read, inventory, plan, read, send, uuids};
use tidy_core::{
    Cell, DisplayId, Grid, ItemId, KeepRule, RawReply, Session, Violation, WireFlags, build_payload,
};
use tidy_sim::fixture::{folder, packed_page};
use tidy_sim::{App, Icon, Quirks, SbState, SetOutcome, SimDevice};

// ---- fixtures ---------------------------------------------------------------------------------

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
fn read_of(dock: Vec<Value>, pages: Vec<Vec<Value>>) -> Read {
    let mut lists = vec![Value::Array(dock)];
    lists.extend(pages.into_iter().map(Value::Array));
    let mut out = Vec::new();
    Value::Array(lists).to_writer_binary(&mut out).unwrap();
    let reply = RawReply::parse(Bytes::from(out)).unwrap();
    let session = Session::read(&reply, Arc::new(Grid::default())).unwrap().0;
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

fn not_kept(v: &[Violation], rule: KeepRule) -> bool {
    v.iter()
        .any(|x| matches!(x, Violation::NotKept { rule: r, .. } if *r == rule))
}

fn violations(src: &Read, inv: &tidy_core::Inventory) -> Vec<Violation> {
    plan(src, inv, src.layout(), WireFlags::default())
        .err()
        .map(tidy_core::Rejection::into_violations)
        .unwrap_or_default()
}

// ---- 1: a folder's key never takes an item's pin -----------------------------------------------

/// Finding 1: the sim keys a folder `folder:<name>:<members>`. An app whose id spells that key,
/// pinned to a cell, gave the folder its pin, and the app moved one cell on. The payload was
/// accepted with the target cells. The sim now keys folders apart from items (P35: a folder has
/// no id), so the app lands on its pin, on every cell and every profile.
#[test]
fn r4_f1_an_app_whose_id_spells_a_folder_key_keeps_its_pin() {
    let spelled = "folder:Tools:x.child";
    for (name, quirks) in Quirks::profiles() {
        for cell in 1..24u8 {
            let mut state = SbState::empty();
            for id in ["x.child", spelled] {
                state.install(App::user(id, "Fake"));
            }
            let tools = folder("Tools", vec![vec![Icon::app("x.child")]]);
            let page = packed_page(&mut state, vec![tools, Icon::app(spelled)]);
            state.pages = vec![page];
            let mut dev = SimDevice::new(state, quirks.clone());
            let src = read(&mut dev);
            let inv = inventory(&dev);
            let item = ItemId::Display(DisplayId::parse(spelled).unwrap());
            let target = src.layout().pin(&item, Cell::new(cell).unwrap()).unwrap();
            let v = plan(&src, &inv, &target, WireFlags::default()).unwrap();
            let built = build_payload(&v, &inv, &mut uuids()).unwrap();
            send(&mut dev, &built);
            let slots = &dev.state().pages[0].slots;
            let at = |folder: bool| {
                slots
                    .iter()
                    .find(|s| s.icon.is_folder() == folder)
                    .map(|s| s.cell)
            };
            assert_eq!(
                (at(true), at(false)),
                (Some(0), Some(cell)),
                "{name}, pin at {cell}"
            );
        }
    }
}

// ---- 2: a widget's selection is one of its settings ids ---------------------------------------

fn single(unique: Option<Value>, selected: Option<Value>) -> Value {
    let mut pairs = vec![
        (
            "displayIdentifier",
            s("6F1C0000-0000-4000-8000-0000000000E1"),
        ),
        ("elementType", s("widget")),
        ("gridSize", s("small")),
        ("iconType", s("custom")),
    ];
    pairs.extend(unique.map(|u| ("uniqueIdentifier", u)));
    pairs.extend(selected.map(|u| ("userSelectedElementIdentifier", u)));
    dict(pairs)
}

fn stack(selected: Option<Value>) -> Value {
    let element = |u: &str| dict(vec![("uniqueIdentifier", s(u))]);
    let mut pairs = vec![
        (
            "displayIdentifier",
            s("6F1C0000-0000-4000-8000-0000000000E2"),
        ),
        (
            "elements",
            Value::Array(vec![element("x.e1"), element("x.e2")]),
        ),
        ("gridSize", s("small")),
        ("iconType", s("custom")),
    ];
    pairs.extend(selected.map(|u| ("userSelectedElementIdentifier", u)));
    dict(pairs)
}

/// The selection the sim reads back for the one widget of a state.
fn read_back_selection(dev: &mut SimDevice) -> Option<String> {
    let back = Value::from_reader(std::io::Cursor::new(dev.get_icon_state())).unwrap();
    back.as_array()
        .unwrap()
        .iter()
        .flat_map(|l| l.as_array().unwrap())
        .filter_map(Value::as_dictionary)
        .find(|d| d.contains_key("gridSize"))
        .and_then(|d| d.get("userSelectedElementIdentifier"))
        .and_then(Value::as_string)
        .map(str::to_owned)
}

/// Finding 2: a single widget with `uniqueIdentifier` `x.settings` and a selection `x.selected`,
/// and a stack with a Boolean selection, both passed; every profile read back `x.settings` as
/// the single widget's selection and the stack without one. A selection must be a string that
/// names a settings id of the item.
#[test]
fn r4_f2_a_selection_that_names_no_settings_id_is_refused() {
    let inv_ids = ["x.one"];
    let refused = [
        single(Some(s("x.settings")), Some(s("x.selected"))),
        single(Some(s("x.settings")), Some(Value::Boolean(true))),
        stack(Some(Value::Boolean(true))),
        stack(Some(s("x.e3"))),
        stack(Some(Value::Integer(1.into()))),
    ];
    for w in refused {
        let src = read_of(vec![], vec![vec![w.clone()], vec![app("x.one")]]);
        let dev = phone_with(&inv_ids, Quirks::ideal());
        let v = violations(&src, &inventory(&dev));
        assert!(not_kept(&v, KeepRule::WidgetId), "{w:?}: {v:?}");
    }
    // The hazard, on every profile: the single widget reads back with its settings id as its
    // selection, the stack without the Boolean.
    for (name, quirks) in Quirks::profiles() {
        let mut dev = phone_with(&inv_ids, quirks);
        let state = Value::Array(vec![
            Value::Array(vec![]),
            Value::Array(vec![single(Some(s("x.settings")), Some(s("x.selected")))]),
        ]);
        assert!(matches!(
            dev.set_icon_state(&frame(&state)).outcome,
            SetOutcome::Applied(_)
        ));
        assert_eq!(
            read_back_selection(&mut dev).as_deref(),
            Some("x.settings"),
            "{name}"
        );
    }
}

/// Finding 2, the property: every single widget and stack built from these settings ids and
/// selections is refused, or reads back on every profile with the selection it was sent with
/// (a stack's may be dropped where the profile drops one, P14).
#[test]
fn r4_f2_an_accepted_selection_reads_back_unchanged() {
    let opts = || {
        [
            None,
            Some(s("x.a")),
            Some(s("x.b")),
            Some(Value::Boolean(false)),
            Some(s("")),
        ]
    };
    let mut widgets = Vec::new();
    for unique in opts() {
        for selected in opts() {
            widgets.push(single(unique.clone(), selected));
        }
    }
    for selected in opts().into_iter().chain([Some(s("x.e1")), Some(s("x.e2"))]) {
        widgets.push(stack(selected));
    }
    let mut landed = 0;
    for w in widgets {
        let is_stack = w.as_dictionary().unwrap().contains_key("elements");
        for (name, quirks) in Quirks::profiles() {
            let mut dev = phone_with(&["x.one"], quirks.clone());
            let src = read_of(vec![], vec![vec![w.clone()], vec![app("x.one")]]);
            let inv = inventory(&dev);
            let Ok(v) = plan(&src, &inv, src.layout(), WireFlags::default()) else {
                continue;
            };
            let Ok(built) = build_payload(&v, &inv, &mut uuids()) else {
                continue;
            };
            let sent = built.state().as_dictionary().unwrap()["iconLists"]
                .as_array()
                .unwrap()[0]
                .as_array()
                .unwrap()[0]
                .as_dictionary()
                .unwrap()
                .get("userSelectedElementIdentifier")
                .and_then(Value::as_string)
                .map(str::to_owned);
            send(&mut dev, &built);
            let back = read_back_selection(&mut dev);
            let dropped = is_stack && quirks.stack_selection_dropped && back.is_none();
            assert!(
                back == sent || dropped,
                "{name}: {w:?} went out with {sent:?}, read back {back:?}"
            );
            landed += 1;
        }
    }
    assert!(landed > 0, "no widget was accepted");
}

// ---- 3: only an icon covers an installed app ----------------------------------------------------

/// Finding 3: installed app `x.app` was off the screen and not in `ignored`, and a widget with
/// display id `x.app` was on the screen. Validation and the self-check both took the widget for
/// the app. A widget never covers an app, and a widget id that is an installed app's is refused
/// (K3: an id names one kind of item).
#[test]
fn r4_f3_a_widget_with_an_app_id_is_refused() {
    let widget = dict(vec![
        ("displayIdentifier", s("x.app")),
        ("elementType", s("widget")),
        ("gridSize", s("small")),
        ("iconType", s("custom")),
    ]);
    let src = read_of(vec![], vec![vec![widget], vec![app("x.one")]]);
    let dev = phone_with(&["x.one", "x.app"], Quirks::ideal());
    let inv = inventory(&dev);
    let v = violations(&src, &inv);
    assert!(not_kept(&v, KeepRule::IdKind), "{v:?}");

    // Hidden apps count too: they are on the screen or in `ignored` like any other.
    let mut state = SbState::empty();
    state.install(App::user("x.one", "Fake"));
    state.install(App::user("x.app", "Fake").hidden());
    let dev = SimDevice::new(state, Quirks::ideal());
    let v = violations(&src, &inventory(&dev));
    assert!(not_kept(&v, KeepRule::IdKind), "{v:?}");

    // A widget whose id is no installed app's still goes.
    let dev = phone_with(&["x.one", "x.other"], Quirks::ideal());
    assert_eq!(violations(&src, &inventory(&dev)), []);
}

// ---- 5: a widget shares its page with nothing ---------------------------------------------------

/// Finding 5: K8 trusted the sim's P25 rule (a reorder from 20 cells in use, a leading widget
/// kept). No phone has shown either, so a page with a widget-like item and any other item is
/// refused, and a widget alone on its page goes.
#[test]
fn r4_f5_a_widget_beside_another_item_is_refused() {
    let widget = |id: &str, size: &str| {
        dict(vec![
            ("displayIdentifier", s(id)),
            ("elementType", s("widget")),
            ("gridSize", s(size)),
            ("iconType", s("custom")),
        ])
    };
    let dev = phone_with(&["x.a", "x.b", "x.c"], Quirks::ideal());
    let inv = inventory(&dev);
    for page in [
        // Each of these passed on 96c6de9: under 20 cells in use, or one widget first.
        vec![widget("x.w1", "small"), app("x.a")],
        vec![app("x.a"), widget("x.w1", "small")],
        vec![widget("x.w1", "medium"), widget("x.w2", "medium")],
        vec![widget("x.w1", "large"), app("x.a"), app("x.b"), app("x.c")],
    ] {
        let src = read_of(vec![], vec![page]);
        let v = violations(&src, &inv);
        assert_eq!(
            v,
            [Violation::PlacementUnknown(src.layout().pages()[0].key())]
        );
    }
    let src = read_of(
        vec![],
        vec![
            vec![widget("x.w1", "large")],
            vec![app("x.a"), app("x.b"), app("x.c")],
        ],
    );
    assert_eq!(violations(&src, &inv), []);
}

// ---- 7: an installed app prints no text from the phone ----------------------------------------

/// Finding 7: `InstalledApp` derived `Debug` and printed its bundle id and name.
#[test]
fn r4_f7_an_installed_app_prints_shapes_only() {
    let mut state = SbState::empty();
    state.install(App::user("com.example.secret", "Secret Name"));
    let dev = SimDevice::new(state, Quirks::ideal());
    let inv = inventory(&dev);
    let app = inv.get("com.example.secret").unwrap();
    let text = format!("{app:?} {app:#?}");
    for word in ["secret", "Secret", "example"] {
        assert!(!text.contains(word), "{text}");
    }
    assert!(text.contains("bundle_len: 18"), "{text}");
}
