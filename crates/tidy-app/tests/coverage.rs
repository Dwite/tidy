//! Review r4 of PR 16: everything a send can change on the phone is either inside the
//! observation a decision binds (`PhoneRead`: content and grid) or named on the sheet before
//! the click, for Apply and Restore alike. The list comes from what the payload writes and from
//! what the sim's apply changes, not from a hand-kept list: a key or a field with no part, or a
//! part that is neither read nor named, fails here.
//!
//! Review r5: each key and each field is checked on its own. A table gives its part; the test
//! changes only that key (in a payload the sim applies) or that field (in the sim's state) and
//! looks at the read: a key or field of a part a read shows must change `PhoneRead`, one of a
//! named part must not.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::{Ui, needs_attention};
use plist::{Dictionary, Value};
use tidy_app::demo::DemoPhone;
use tidy_app::demo::parts::{Unwritten, changed};
use tidy_app::engine::{Backend, load_blocking};
use tidy_app::sheet::{Sheet, unchecked, unread_text};
use tidy_core::{
    Cell, DockTile, Layout, PhoneRead, Source, Tile, WireFlags, WriteContext, Written,
    build_payload, validate,
};
use tidy_sim::SbState;
use tidy_sim::model::{Footprint, Icon, IconKind, Page, Slot, Widget};

/// The part each top-level key of the payload writes.
const STATE_KEYS: [(&str, Written); 5] = [
    ("buttonBar", Written::Items),
    ("iconLists", Written::Items),
    ("ignored", Written::Library),
    ("listUniqueIdentifiers", Written::Cells),
    ("listMetadata", Written::Cells),
];

/// The part each item key writes when the payload adds it or gives it a value the read did
/// not have.
const ITEM_KEYS: [(&str, Written); 5] = [
    ("iconLists", Written::Items),
    ("listType", Written::Items),
    ("displayName", Written::Items),
    ("uniqueIdentifier", Written::Items),
    ("iconModDate", Written::IconDates),
];

fn part_of(table: &[(&str, Written)], key: &str) -> Written {
    table
        .iter()
        .find(|(k, _)| *k == key)
        .unwrap_or_else(|| panic!("{key} has no row in the table"))
        .1
}

/// Each key maps to its own part, row by row.
#[test]
fn each_payload_key_maps_to_the_part_in_its_row() {
    for (key, want) in STATE_KEYS {
        assert_eq!(Written::of_state_key(key), Some(want), "top-level {key}");
    }
    for (key, want) in ITEM_KEYS {
        assert_eq!(Written::of_item_key(key), Some(want), "item key {key}");
    }
}

/// A part is covered: a read shows it, or the sheets have words for it.
fn covered(w: Written) -> bool {
    w.read_shows() || unread_text(w).is_some()
}

#[test]
fn every_part_is_read_or_has_words_and_the_sheets_name_every_unread_one() {
    for w in Written::ALL {
        assert!(covered(w), "{w:?} is neither read nor named");
        assert_eq!(unread_text(w).is_some(), !w.read_shows(), "{w:?}");
    }
    let named: BTreeSet<Written> = unchecked().into_iter().collect();
    let unread: BTreeSet<Written> = Written::unread().collect();
    assert_eq!(named, unread);
}

/// Every item dictionary of the source layout.
fn source_dicts(l: &Layout) -> Vec<Dictionary> {
    let mut out = Vec::new();
    let folder = |f: &tidy_core::Folder, out: &mut Vec<Dictionary>| {
        // The model holds a folder's name, not its rest: the read had it as `displayName`.
        let mut d = f.rest().as_dictionary().clone();
        if !d.contains_key("displayName") {
            d.insert(
                "displayName".to_owned(),
                Value::String(tidy_app::labels::folder_label(f)),
            );
        }
        out.push(d);
        out.extend(f.icons().map(|i| i.raw().as_dictionary().clone()));
    };
    for t in l.dock() {
        match t {
            DockTile::Icon(i) => out.push(i.raw().as_dictionary().clone()),
            DockTile::Folder(f) => folder(f, &mut out),
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            match t {
                Tile::Folder(f) => folder(f, &mut out),
                Tile::Icon(i) => out.push(i.raw().as_dictionary().clone()),
                Tile::Widget(w) => out.push(w.raw().as_dictionary().clone()),
                Tile::Opaque(o) => out.push(o.raw().as_dictionary().clone()),
            }
        }
    }
    out
}

/// What names an item dictionary across a read and a write.
fn identity(d: &Dictionary) -> Option<(&'static str, String)> {
    for key in ["displayIdentifier", "bundleIdentifier", "displayName"] {
        if let Some(Value::String(s)) = d.get(key) {
            return Some((key, s.clone()));
        }
    }
    None
}

/// The parts each item of a payload list writes: a key the source item has with the same value
/// is the read's own; any other key must have a part.
fn item_parts(items: &[Value], source: &[Dictionary], out: &mut BTreeSet<Written>) {
    for item in items {
        let d = item.as_dictionary().expect("an item is a dictionary");
        let id = identity(d).expect("an item the read named");
        let src = source
            .iter()
            .find(|s| identity(s).as_ref() == Some(&id))
            .unwrap_or_else(|| panic!("no source item for {id:?}"));
        for (k, v) in d {
            if src.get(k) == Some(v) && k != "iconLists" {
                out.insert(Written::Items);
                continue;
            }
            let part = Written::of_item_key(k)
                .unwrap_or_else(|| panic!("the payload writes item key {k} with no part"));
            assert_eq!(part, part_of(&ITEM_KEYS, k), "{k}");
            out.insert(part);
        }
        if let Some(Value::Array(pages)) = d.get("iconLists") {
            for p in pages {
                item_parts(p.as_array().expect("a folder page"), source, out);
            }
        }
    }
}

/// The payload of an edited Demo draft with a pin (its `iconState`), and the layout it was
/// made from.
fn demo_payload() -> (Dictionary, Layout) {
    let backend = Backend::Demo(Arc::new(DemoPhone::new()));
    let loaded = load_blocking(&backend).expect("the Demo loads");
    let mut session = loaded.session;
    let inventory = loaded.inventory.expect("the Demo's apps");
    let first = session.layout().pages()[0].tiles()[0].id();
    let target = session.layout().pages()[2].key();
    session
        .move_item(
            &first,
            tidy_core::Place {
                container: tidy_core::Container::Page(target),
                index: 0,
            },
        )
        .expect("a move");
    let pinned = session.layout().pages()[0].tiles()[0].id();
    session
        .pin(&pinned, Cell::new(20).expect("a cell"))
        .expect("a pin");
    let draft = session.layout().clone();
    let cx = WriteContext {
        source: Source::of(backend.udid(), &session),
        inventory: &inventory,
        grid: draft.grid(),
        flags: &WireFlags::default(),
    };
    let v = validate(&draft, &cx).unwrap_or_else(|r| panic!("{}", r.reveal()));
    let mut n = 0u32;
    let payload = build_payload(&v, &inventory, &mut || {
        n += 1;
        tidy_core::PageUuid::parse(&format!("00000000-0000-4000-8000-{n:012}")).expect("a uuid")
    })
    .expect("a payload");
    let state = payload
        .state()
        .as_dictionary()
        .expect("the dictionary form")
        .clone();
    (state, session.base().clone())
}

/// The payload of an edited Demo draft with a pin, key by key: each top-level key and each item
/// key the payload adds or changes maps to a part, and each part is read or named.
#[test]
fn every_key_the_payload_writes_is_read_or_named() {
    let (state, base) = demo_payload();
    let source = source_dicts(&base);
    let mut parts = BTreeSet::new();
    for (k, v) in &state {
        let part = Written::of_state_key(k)
            .unwrap_or_else(|| panic!("the payload writes top-level key {k} with no part"));
        assert_eq!(part, part_of(&STATE_KEYS, k), "{k}");
        parts.insert(part);
        match k.as_str() {
            "buttonBar" => item_parts(v.as_array().expect("the dock"), &source, &mut parts),
            "iconLists" => {
                for page in v.as_array().expect("the pages") {
                    item_parts(page.as_array().expect("a page"), &source, &mut parts);
                }
            }
            _ => {}
        }
    }
    for want in [
        Written::Items,
        Written::Library,
        Written::Cells,
        Written::IconDates,
    ] {
        assert!(
            parts.contains(&want),
            "the payload never wrote {want:?}: {parts:?}"
        );
    }
    for w in &parts {
        assert!(
            covered(*w),
            "the payload writes {w:?}, neither read nor named"
        );
    }
}

/// Send `state` (an `iconState`) to a fresh Demo phone that keeps a write as sent: the phone's
/// whole state after it, and what a read shows.
fn applied(state: &Dictionary) -> (SbState, PhoneRead) {
    let phone = common::exact_phone();
    let mut req = Dictionary::new();
    req.insert(
        "command".to_owned(),
        Value::String("setIconState".to_owned()),
    );
    req.insert("iconState".to_owned(), Value::Dictionary(state.clone()));
    let mut bytes = Vec::new();
    Value::Dictionary(req)
        .to_writer_binary(&mut bytes)
        .expect("a plist");
    let mut out = None;
    phone.edit(|d| {
        let r = d.set_icon_state(&bytes);
        assert!(
            matches!(r.outcome, tidy_sim::SetOutcome::Applied(_)),
            "{:?}",
            r.outcome
        );
        out = Some(d.state().clone());
    });
    (out.expect("the state"), phone.observe())
}

fn array<'a>(d: &'a mut Dictionary, key: &str) -> &'a mut Vec<Value> {
    d.get_mut(key)
        .and_then(Value::as_array_mut)
        .unwrap_or_else(|| panic!("{key} is a list"))
}

/// The first item of the payload's pages that `pick` accepts.
fn item(state: &mut Dictionary, pick: impl Fn(&Dictionary) -> bool) -> &mut Dictionary {
    array(state, "iconLists")
        .iter_mut()
        .flat_map(|p| p.as_array_mut().expect("a page").iter_mut())
        .filter_map(Value::as_dictionary_mut)
        .find(|d| pick(d))
        .expect("an item of that kind")
}

fn is_folder(d: &Dictionary) -> bool {
    d.get("listType").and_then(Value::as_string) == Some("folder")
}

/// Each key of the payload on its own: the sim applies the payload with only that key changed.
/// A key of a part a read shows changes the read; a key of a named part changes the phone, in
/// that part only, and leaves the read as it was.
#[test]
fn each_payload_key_changes_the_read_only_when_its_part_is_read() {
    type Change = fn(&mut Dictionary);
    let state_keys: [(&str, Change); 5] = [
        ("buttonBar", |s| array(s, "buttonBar").reverse()),
        ("iconLists", |s| {
            let page = array(s, "iconLists")[0].as_array_mut().expect("page 1");
            page.swap(0, 1);
        }),
        // An app on the screen also listed in the App Library.
        ("ignored", |s| {
            let id = item(s, |d| d.contains_key("bundleIdentifier"))
                .get("bundleIdentifier")
                .cloned()
                .expect("an app");
            array(s, "ignored").push(id);
        }),
        ("listUniqueIdentifiers", |s| {
            array(s, "listUniqueIdentifiers")[0] =
                Value::String("00000000-0000-4000-8000-0000000000AA".to_owned());
        }),
        ("listMetadata", |s| {
            s.insert(
                "listMetadata".to_owned(),
                Value::Dictionary(Dictionary::new()),
            );
        }),
    ];
    let item_keys: [(&str, Change); 5] = [
        ("iconLists", |s| {
            let f = item(s, is_folder);
            let page = array(f, "iconLists")[0].as_array_mut().expect("a page");
            page.swap(0, 1);
        }),
        ("listType", |s| {
            item(s, is_folder).insert("listType".to_owned(), Value::String("category".to_owned()));
        }),
        ("displayName", |s| {
            item(s, is_folder).insert(
                "displayName".to_owned(),
                Value::String("Work Too".to_owned()),
            );
        }),
        ("uniqueIdentifier", |s| {
            item(s, |d| {
                d.contains_key("gridSize") && !d.contains_key("elements")
            })
            .insert(
                "uniqueIdentifier".to_owned(),
                Value::String("another-widget-config".to_owned()),
            );
        }),
        ("iconModDate", |s| {
            item(s, |d| d.contains_key("bundleIdentifier")).insert(
                "iconModDate".to_owned(),
                Value::Date(std::time::UNIX_EPOCH.into()),
            );
        }),
    ];
    let (payload, _) = demo_payload();
    let (state0, read0) = applied(&payload);
    // The part the code gives each key, not the table's: the read decides whether it is right.
    let cases = state_keys
        .iter()
        .map(|(k, f)| (format!("top-level {k}"), Written::of_state_key(k), *f))
        .chain(
            item_keys
                .iter()
                .map(|(k, f)| (format!("item key {k}"), Written::of_item_key(k), *f)),
        );
    for (what, part, change) in cases {
        let part = part.unwrap_or_else(|| panic!("{what} has no part"));
        let mut p = payload.clone();
        change(&mut p);
        let (state1, read1) = applied(&p);
        let (parts, other) = changed(&state0, &state1);
        assert!(other.is_empty(), "{what}: {other:?}");
        if part == Written::Library {
            // The App Library is the installed apps no page holds: the screen a read shows
            // decides it (with the inventory read again right before the send). `ignored`
            // alone changes nothing on the phone.
            assert!(parts.is_empty() && read1 == read0, "{what}: {parts:?}");
            continue;
        }
        assert!(!parts.is_empty(), "{what} changed nothing on the phone");
        if part.read_shows() {
            assert_ne!(
                read1, read0,
                "{what} is {part:?}, a read part, and the read missed it"
            );
        } else {
            assert_eq!(
                read1, read0,
                "{what} is {part:?}, a named part, and the read shows it"
            );
            assert_eq!(parts, BTreeSet::from([part]), "{what}");
        }
    }
}

/// What a sim field's row expects: a part, a field a send must not change, or the sim's own
/// bookkeeping.
#[derive(Debug)]
enum Want {
    Part(Written),
    /// A part tidy names before every send, though the Demo's read happens to show it: a real
    /// phone need not export it.
    NamedThoughShown(Written),
    Unwritten(&'static str),
    Bookkeeping,
}

fn widget(s: &mut SbState, stack: bool) -> &mut Icon {
    s.pages
        .iter_mut()
        .flat_map(|p| p.slots.iter_mut().map(|x| &mut x.icon))
        .find(|i| matches!(&i.kind, IconKind::Widget(w) if w.stack == stack))
        .expect("the widget")
}

fn widget_of(i: &mut Icon) -> &mut Widget {
    match &mut i.kind {
        IconKind::Widget(w) => w,
        _ => unreachable!(),
    }
}

/// A change of one field of the sim's state.
type FieldChange = fn(&mut SbState);

/// One row per field of the sim's state: its name, what it is, and a change of it alone.
#[allow(clippy::too_many_lines)] // one row per field
fn sim_rows() -> Vec<(&'static str, Want, FieldChange)> {
    vec![
        ("udid", Want::Unwritten("udid"), |s| s.udid.push('0')),
        ("device_name", Want::Unwritten("device_name"), |s| {
            s.device_name.push('!');
        }),
        ("model", Want::Unwritten("model"), |s| s.model.push('!')),
        ("ios_version", Want::Unwritten("ios_version"), |s| {
            s.ios_version.push_str(".1");
        }),
        ("grid", Want::Unwritten("grid"), |s| {
            let g = s.grid;
            s.grid =
                tidy_sim::model::Grid::new(5, g.rows(), g.dock(), g.folder_cols(), g.folder_rows())
                    .expect("a grid");
        }),
        ("apps", Want::Unwritten("apps"), |s| {
            s.apps.values_mut().next().expect("an app").name.push('!');
        }),
        ("web_items", Want::Unwritten("web_items"), |s| {
            s.web_items
                .values_mut()
                .next()
                .expect("a web item")
                .insert("extra".to_owned(), Value::Boolean(true));
        }),
        ("unreported_web", Want::Unwritten("unreported_web"), |s| {
            s.unreported_web.push(Dictionary::new());
        }),
        ("next_id", Want::Bookkeeping, |s| s.next_id += 1),
        ("dock", Want::Part(Written::Items), |s| {
            s.dock.pop();
        }),
        ("pages", Want::Part(Written::Items), |s| {
            s.pages.push(Page {
                id: "00000000-0000-4000-8000-0000000000BB".to_owned(),
                slots: Vec::new(),
                pins: std::collections::BTreeMap::new(),
                hidden: false,
            });
        }),
        ("Page.id", Want::Part(Written::Cells), |s| {
            "00000000-0000-4000-8000-0000000000CC".clone_into(&mut s.pages[0].id);
        }),
        ("Page.slots", Want::Part(Written::Items), |s| {
            s.pages[0].slots.pop();
        }),
        ("Page.pins", Want::Part(Written::Cells), |s| {
            let id = s.pages[0].slots[0].icon.id.clone();
            s.pages[0].pins.insert(id, 0);
        }),
        ("Page.hidden", Want::Part(Written::HiddenPages), |s| {
            s.pages[1].hidden = true;
        }),
        ("Slot.cell", Want::Part(Written::Cells), |s| {
            let page = s
                .pages
                .iter_mut()
                .find(|p| p.slots.len() == 1 && p.slots[0].icon.is_widget())
                .expect("a widget page");
            page.slots[0].cell = 4;
        }),
        ("Slot.icon", Want::Part(Written::Items), |s| {
            let slot = &mut s.pages[0].slots[0];
            let mut fresh = Icon::app("app.tidy.demo.fresh");
            if let Some(date) = slot.icon.raw.get("iconModDate") {
                fresh.raw.insert("iconModDate".to_owned(), date.clone());
            }
            slot.icon = fresh;
        }),
        ("Icon.id", Want::Part(Written::Items), |s| {
            let i = &mut s.dock[0];
            "app.tidy.demo.another".clone_into(&mut i.id);
            for k in ["bundleIdentifier", "displayIdentifier"] {
                i.raw.insert(
                    k.to_owned(),
                    Value::String("app.tidy.demo.another".to_owned()),
                );
            }
        }),
        ("Icon.kind", Want::Part(Written::Items), |s| {
            let i = &mut s.dock[0];
            i.kind = IconKind::Offloaded;
            i.raw.remove("bundleIdentifier");
        }),
        ("Icon.raw", Want::Part(Written::Items), |s| {
            s.dock[0]
                .raw
                .insert("bundleVersion".to_owned(), Value::String("9".to_owned()));
        }),
        (
            "Icon.raw iconModDate",
            Want::Part(Written::IconDates),
            |s| {
                s.dock[0].raw.insert(
                    "iconModDate".to_owned(),
                    Value::Date(std::time::UNIX_EPOCH.into()),
                );
            },
        ),
        ("Icon.kind folder pages", Want::Part(Written::Items), |s| {
            let folder = s.pages[0]
                .slots
                .iter_mut()
                .find(|x| x.icon.is_folder())
                .expect("a folder");
            if let IconKind::Folder(pages) = &mut folder.icon.kind {
                pages[0].pop();
            }
        }),
        ("Widget.footprint", Want::Part(Written::Items), |s| {
            let i = widget(s, false);
            i.raw
                .insert("gridSize".to_owned(), Value::String("medium".to_owned()));
            widget_of(i).footprint = Footprint { w: 4, h: 2 };
        }),
        ("Widget.stack", Want::Part(Written::Items), |s| {
            let i = widget(s, false);
            i.raw.insert(
                "elements".to_owned(),
                Value::Array(vec![Value::Dictionary(Dictionary::new())]),
            );
            widget_of(i).stack = true;
        }),
        ("Widget.uid", Want::Part(Written::Items), |s| {
            widget_of(widget(s, false)).uid = Some("another-widget-config".to_owned());
        }),
        // The Demo exports a stack's selection as `userSelectedElementIdentifier`; a phone need
        // not (P14), so tidy names it whatever this read shows.
        (
            "Widget.chosen",
            Want::NamedThoughShown(Written::StackChoice),
            |s| {
                let i = widget(s, true);
                let second = i
                    .raw
                    .get("elements")
                    .and_then(Value::as_array)
                    .and_then(|e| e.get(1))
                    .and_then(Value::as_dictionary)
                    .and_then(|d| d.get("uniqueIdentifier"))
                    .and_then(Value::as_string)
                    .expect("a second element")
                    .to_owned();
                widget_of(i).chosen = Some(second);
            },
        ),
    ]
}

/// Each field of the sim's state on its own: one row per field with its part, the field changed
/// alone on the Demo phone. `parts::changed` gives that part and nothing else; a field of a part
/// a read shows changes `PhoneRead`, one of a named part does not. Where the sim keeps a fact
/// twice (an icon's id and kind, a widget's footprint and stack, all derived from its `raw`),
/// the row changes both copies, as the sim's apply does.
#[test]
fn each_sim_field_changes_the_read_only_when_its_part_is_read() {
    // Every field by name, with no `..`: a field the sim adds does not compile here until it
    // has a row below.
    let seed = tidy_app::demo::seed();
    let SbState {
        udid: _,
        device_name: _,
        model: _,
        ios_version: _,
        grid: _,
        dock: _,
        pages: _,
        apps: _,
        web_items: _,
        unreported_web: _,
        next_id: _,
    } = &seed;
    let Page {
        id: _,
        slots: _,
        pins: _,
        hidden: _,
    } = &seed.pages[0];
    let Slot { cell: _, icon: _ } = &seed.pages[0].slots[0];
    let Icon {
        id: _,
        kind: _,
        raw: _,
    } = &seed.dock[0];
    let mut copy = seed.clone();
    let Widget {
        footprint,
        stack: _,
        uid: _,
        chosen: _,
    } = widget_of(widget(&mut copy, false));
    let Footprint { w: _, h: _ } = footprint;

    for (field, want, change) in sim_rows() {
        let phone = DemoPhone::new();
        let mut before = None;
        phone.edit(|d| before = Some(d.state().clone()));
        let before = before.expect("the state");
        let read0 = phone.observe();
        phone.edit(|d| change(d.state_mut()));
        let mut after = None;
        phone.edit(|d| after = Some(d.state().clone()));
        let (parts, other) = changed(&before, &after.expect("the state"));
        match want {
            Want::Part(part) => {
                assert_eq!(parts, BTreeSet::from([part]), "{field}");
                assert!(other.is_empty(), "{field}: {other:?}");
                assert_eq!(
                    phone.observe() != read0,
                    part.read_shows(),
                    "{field} is {part:?}: a read {}",
                    if part.read_shows() {
                        "misses it"
                    } else {
                        "shows it"
                    }
                );
            }
            Want::NamedThoughShown(part) => {
                assert_eq!(parts, BTreeSet::from([part]), "{field}");
                assert!(other.is_empty(), "{field}: {other:?}");
                assert!(!part.read_shows() && unread_text(part).is_some(), "{field}");
                assert_ne!(phone.observe(), read0, "{field}: the Demo's read shows it");
            }
            Want::Unwritten(name) => {
                assert!(parts.is_empty(), "{field}: {parts:?}");
                assert_eq!(other, BTreeSet::from([Unwritten(name)]), "{field}");
            }
            Want::Bookkeeping => {
                assert!(parts.is_empty() && other.is_empty(), "{field}");
            }
        }
    }
}

fn move_stack(d: &mut tidy_sim::SimDevice) {
    let page = d
        .state_mut()
        .pages
        .iter_mut()
        .find(|p| {
            p.slots.len() == 1
                && matches!(&p.slots[0].icon.kind, tidy_sim::model::IconKind::Widget(w) if w.stack)
        })
        .expect("the stack page");
    page.slots[0].cell = 4;
}

/// What each send changed on the phone, from the sim's whole state: no field outside a part, and
/// every part is read or named on the sheet the person clicked, the review for Apply and the
/// offer for Restore.
#[test]
fn every_part_a_send_changes_is_read_or_named_on_the_sheet() {
    // Apply over a phone with a hidden page and a stack in cell 4.
    let phone = DemoPhone::new();
    phone.edit(|d| d.state_mut().pages[1].hidden = true);
    phone.edit(move_stack);
    let mut ui = Ui::on(phone, false);
    ui.edit(tidy_app::scenes::edited);
    ui.click("review");
    let Sheet::Review(r) = ui.rt.state.sheet() else {
        panic!("the review is open")
    };
    let review: BTreeSet<Written> = r.unchecked.iter().copied().collect();
    ui.click("apply");
    ui.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    check_send(&ui.phone.sent()[0], &review, "Apply");

    // Restore over an offer, after the phone hid a page and moved the stack.
    let mut ui = needs_attention();
    ui.phone.edit(|d| d.state_mut().pages[1].hidden = true);
    ui.phone.edit(move_stack);
    let Sheet::Done(f) = ui.rt.state.sheet() else {
        panic!("the offer is open")
    };
    let offer: BTreeSet<Written> = f.unchecked.iter().copied().collect();
    ui.click("restore");
    ui.wait("the restore ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    assert_eq!(ui.phone.sends(), 2);
    let restore = &ui.phone.sent()[1];
    for want in [Written::HiddenPages, Written::Cells] {
        assert!(restore.changed.contains(&want), "{:?}", restore.changed);
    }
    check_send(restore, &offer, "Restore");
}

fn check_send(rec: &tidy_app::demo::SendRecord, named: &BTreeSet<Written>, what: &str) {
    assert!(
        rec.unwritten.is_empty(),
        "{what} changed fields no part covers: {:?}",
        rec.unwritten
    );
    for w in &rec.changed {
        assert!(
            w.read_shows() || named.contains(w),
            "{what} changed {w:?}, which a read does not show and the sheet did not name: {named:?}"
        );
    }
}
