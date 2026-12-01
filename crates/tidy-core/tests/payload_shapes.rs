//! Item shapes seen in a read of a real iPhone, as synthetic data (fake ids only).
//!
//! The read is the list form, a binary plist, with fractional `iconModDate` values. Four shapes must
//! go out with their keys unchanged and in the same order:
//!
//! - an app: `{bundleIdentifier, bundleVersion, displayIdentifier, displayName, iconModDate}`;
//! - a folder: `{displayName, iconLists, listType}`;
//! - an offloaded app: `{displayIdentifier, displayName}`, with no `bundleIdentifier`;
//! - a web-app-shaped item: `{bundleIdentifier, displayIdentifier, iconLists, iconType}` with
//!   `iconType` `app` and an empty `iconLists`.
//!
//! The inventory is one `Lookup` message that carries both `LookupResult` and `Status`. A downloading
//! placeholder and an offloaded app are both flagged `IsPlaceholder` and `IsDemotedApp`.

#[path = "common/sim_kit.rs"]
mod sim_kit;

use std::sync::Arc;

use bytes::Bytes;
use plist::{Date, Dictionary, Value};
use sim_kit::{inventory, is_failure, payload, read, send};
use tidy_core::{
    DatePrecision, Grid, HelperList, RawInventory, RawReply, Session, Violation, WireFlags,
    decode_inventory, normalize_dates,
};
use tidy_sim::fixture::folder;
use tidy_sim::{App, Quirks, SbState, SimDevice, Slot};

fn date(text: &str) -> Value {
    Value::Date(Date::from_xml_format(text).unwrap())
}

fn dict(pairs: Vec<(&str, Value)>) -> Value {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.insert(k.to_owned(), v);
    }
    Value::Dictionary(d)
}

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn app(id: &str, name: &str, when: &str) -> Value {
    dict(vec![
        ("bundleIdentifier", s(id)),
        ("bundleVersion", s("1")),
        ("displayIdentifier", s(id)),
        ("displayName", s(name)),
        ("iconModDate", date(when)),
    ])
}

const WEB: &str = "00000000-0000-4000-8000-0000000000AA";

/// The four shapes on page 1 and one more app on page 2. Dock: one app.
fn read_value() -> Value {
    let folder_item = dict(vec![
        ("displayName", s("Group")),
        (
            "iconLists",
            Value::Array(vec![Value::Array(vec![
                app("x.child", "Child", "2026-09-01T10:00:02.250Z"),
                app("x.child2", "Child Two", "2026-09-01T10:00:03.500Z"),
            ])]),
        ),
        ("listType", s("folder")),
    ]);
    let offloaded = dict(vec![
        ("displayIdentifier", s("x.off")),
        ("displayName", s("Offloaded")),
    ]);
    let web = dict(vec![
        ("bundleIdentifier", s("com.example.safari")),
        ("displayIdentifier", s(WEB)),
        ("iconLists", Value::Array(Vec::new())),
        ("iconType", s("app")),
    ]);
    Value::Array(vec![
        Value::Array(vec![app("x.dock", "Dock", "2026-09-01T10:00:01.125Z")]),
        Value::Array(vec![
            app("x.one", "One", "2026-09-01T10:00:04.875Z"),
            folder_item,
            offloaded,
            web,
        ]),
        Value::Array(vec![app("x.two", "Two", "2026-09-01T10:00:05.750Z")]),
    ])
}

fn binary(v: &Value) -> Bytes {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).unwrap();
    Bytes::from(out)
}

/// One `Lookup` message: `LookupResult` and `Status` together. `extra` is `(id, flags)` of more entries.
fn lookup(extra: &[(&str, &[(&str, bool)])]) -> RawInventory {
    let entry = |id: &str, kind: &str, flags: &[(&str, bool)]| {
        let mut pairs = vec![
            ("ApplicationType", s(kind)),
            ("CFBundleDisplayName", s(id)),
            ("CFBundleIdentifier", s(id)),
        ];
        for (k, v) in flags {
            pairs.push((k, Value::Boolean(*v)));
        }
        dict(pairs)
    };
    let mut apps = Dictionary::new();
    for (id, kind) in [
        ("x.dock", "System"),
        ("x.one", "User"),
        ("x.child", "User"),
        ("x.child2", "User"),
        ("x.two", "User"),
        ("com.example.safari", "System"),
    ] {
        apps.insert(id.to_owned(), entry(id, kind, &[]));
    }
    let both = [("IsPlaceholder", true), ("IsDemotedApp", true)];
    apps.insert("x.off".to_owned(), entry("x.off", "User", &both));
    for (id, flags) in extra {
        apps.insert((*id).to_owned(), entry(id, "User", flags));
    }
    let root = dict(vec![
        ("LookupResult", Value::Dictionary(apps)),
        ("Status", s("Complete")),
    ]);
    let raw = tidy_core::RawMessage::parse(binary(&root)).unwrap();
    RawInventory::new(raw.clone(), &raw).unwrap()
}

fn keys(v: &Value) -> Vec<String> {
    v.as_dictionary().unwrap().keys().cloned().collect()
}

fn page(state: &Dictionary, i: usize) -> &Vec<Value> {
    state.get("iconLists").unwrap().as_array().unwrap()[i]
        .as_array()
        .unwrap()
}

#[test]
fn the_four_shapes_keep_their_keys_and_order() {
    let reply = RawReply::parse(binary(&read_value())).unwrap();
    let session = Session::read(&reply, Arc::new(Grid::default()), &tidy_core::Looks::new())
        .unwrap()
        .0;
    assert!(session.base().read_only().is_none());
    let inv = decode_inventory(&lookup(&[("x.library", &[])]), &HelperList::default()).unwrap();
    let src = sim_kit::Read { reply, session };
    let flags = WireFlags::default();
    let built = payload(&src, &inv, src.layout(), flags).unwrap();
    let st = built.state().as_dictionary().unwrap();

    let read = src.reply.value().as_array().unwrap();
    for (i, want_page) in read[1..].iter().enumerate() {
        let want_page = want_page.as_array().unwrap();
        let got_page = page(st, i);
        assert_eq!(got_page.len(), want_page.len());
        for (got, want) in got_page.iter().zip(want_page) {
            assert_eq!(keys(got), keys(want), "keys of {want:?}");
        }
    }
    // The app, the offloaded app and the web-app-shaped item are the read's own dictionaries,
    // with the dates cut to whole seconds.
    let mut want = read[1].clone();
    normalize_dates(&mut want);
    let want = want.as_array().unwrap().clone();
    for n in [0, 2, 3] {
        assert_eq!(page(st, 0)[n], want[n], "item {n}");
    }
    assert_eq!(page(st, 0)[1], want[1], "the folder");
    // The offloaded app is on the screen, so it is not in `ignored`. The library app is. So is
    // the owner of the web-app-shaped item: a web app adds nothing to the screen (spec §5.2).
    let ignored: Vec<&str> = built
        .ignored()
        .iter()
        .map(tidy_core::DisplayId::as_str)
        .collect();
    assert_eq!(ignored, ["com.example.safari", "x.library"]);
}

#[test]
fn as_read_dates_go_out_byte_for_byte() {
    let reply = RawReply::parse(binary(&read_value())).unwrap();
    let session = Session::read(&reply, Arc::new(Grid::default()), &tidy_core::Looks::new())
        .unwrap()
        .0;
    let inv = decode_inventory(&lookup(&[]), &HelperList::default()).unwrap();
    let src = sim_kit::Read { reply, session };
    let flags = WireFlags {
        date_precision: DatePrecision::AsRead,
        ..WireFlags::default()
    };
    let built = payload(&src, &inv, src.layout(), flags).unwrap();
    let st = built.state().as_dictionary().unwrap();
    let read = src.reply.value().as_array().unwrap();
    assert_eq!(st.get("buttonBar").unwrap(), &read[0]);
    assert_eq!(
        st.get("iconLists").unwrap().as_array().unwrap().as_slice(),
        &read[1..]
    );
}

#[test]
fn an_offloaded_icon_missing_from_the_inventory_is_refused() {
    // P4, K4: SpringBoard drops an icon whose app the inventory does not list, so the write is
    // refused instead of sent with a warning.
    let reply = RawReply::parse(binary(&read_value())).unwrap();
    let session = Session::read(&reply, Arc::new(Grid::default()), &tidy_core::Looks::new())
        .unwrap()
        .0;
    let full = lookup(&[]);
    let mut root = full.reply().value().as_dictionary().unwrap().clone();
    let Some(Value::Dictionary(apps)) = root.get_mut("LookupResult") else {
        panic!()
    };
    apps.remove("x.off");
    let inv = decode_inventory(
        &{
            let raw = tidy_core::RawMessage::parse(binary(&Value::Dictionary(root))).unwrap();
            RawInventory::new(raw.clone(), &raw).unwrap()
        },
        &HelperList::default(),
    )
    .unwrap();
    let src = sim_kit::Read { reply, session };
    let r = sim_kit::plan(&src, &inv, src.layout(), WireFlags::default()).unwrap_err();
    assert!(
        matches!(r.violations(), [Violation::NotInstalled(id)] if id.as_str() == "x.off"),
        "{r}"
    );
}

/// The same four shapes on a sim phone: the write is accepted and reads back unchanged.
fn phone(q: &Quirks) -> SimDevice {
    let mut st = SbState::empty();
    for id in ["x.dock", "x.one", "x.child", "x.child2", "x.two"] {
        st.install(App::user(id, id));
    }
    st.install(App::user("x.off", "Offloaded").offloaded().placeholder());
    st.install(App::user("x.library", "Library"));
    st.install(App::system("com.example.safari", "Safari"));
    let icon = |v: Value| {
        let d = v.into_dictionary().unwrap();
        let id = d
            .get("displayIdentifier")
            .and_then(Value::as_string)
            .unwrap()
            .to_owned();
        (id, d)
    };
    let mk = |v: Value, kind: tidy_sim::IconKind| {
        let (id, raw) = icon(v);
        tidy_sim::Icon { id, kind, raw }
    };
    st.dock = vec![mk(
        app("x.dock", "Dock", "2026-09-01T10:00:01.125Z"),
        tidy_sim::IconKind::App,
    )];
    let kids = |v: Value| mk(v, tidy_sim::IconKind::App);
    let group = folder(
        "Group",
        vec![vec![
            kids(app("x.child", "Child", "2026-09-01T10:00:02.250Z")),
            kids(app("x.child2", "Child Two", "2026-09-01T10:00:03.500Z")),
        ]],
    );
    let web_raw = Value::Array(Vec::new());
    let web = {
        let d = dict(vec![
            ("bundleIdentifier", s("com.example.safari")),
            ("displayIdentifier", s(WEB)),
            ("iconLists", web_raw),
            ("iconType", s("app")),
        ]);
        mk(d, tidy_sim::IconKind::WebApp)
    };
    st.web_items.insert(WEB.to_owned(), web.raw.clone());
    let off = mk(
        dict(vec![
            ("displayIdentifier", s("x.off")),
            ("displayName", s("Offloaded")),
        ]),
        tidy_sim::IconKind::Offloaded,
    );
    let one = mk(
        app("x.one", "One", "2026-09-01T10:00:04.875Z"),
        tidy_sim::IconKind::App,
    );
    let two = mk(
        app("x.two", "Two", "2026-09-01T10:00:05.750Z"),
        tidy_sim::IconKind::App,
    );
    for icons in [vec![one, group, off, web], vec![two]] {
        let slots: Vec<Slot> = icons
            .into_iter()
            .enumerate()
            .map(|(i, icon)| Slot {
                cell: u8::try_from(i).unwrap(),
                icon,
            })
            .collect();
        let id = st.fresh_uuid();
        st.pages.push(tidy_sim::Page {
            id,
            slots,
            pins: std::collections::BTreeMap::new(),
            hidden: false,
        });
    }
    SimDevice::new(
        st,
        Quirks {
            reject_fractional_dates: true,
            ..q.clone()
        },
    )
}

#[test]
fn the_four_shapes_round_trip_on_every_profile() {
    for (name, q) in Quirks::profiles() {
        let mut d = phone(&q);
        let src = read(&mut d);
        assert!(src.layout().read_only().is_none(), "{name}");
        let inv = inventory(&d);
        let built = payload(&src, &inv, src.layout(), WireFlags::default()).unwrap();
        let notes = send(&mut d, &built);
        assert!(notes.iter().all(|n| !is_failure(n)), "{name}: {notes:?}");
        let back = read(&mut d);
        let mut before = src.reply.value().clone();
        normalize_dates(&mut before);
        assert_eq!(&before, back.reply.value(), "{name}");
    }
}
