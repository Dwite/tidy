//! Review r4 of PR 16: everything a send can change on the phone is either inside the
//! observation a decision binds (`PhoneRead`: content and grid) or named on the sheet before
//! the click, for Apply and Restore alike. The list comes from what the payload writes and from
//! what the sim's apply changes, not from a hand-kept list: a key or a field with no part, or a
//! part that is neither read nor named, fails here.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::{Ui, needs_attention};
use plist::{Dictionary, Value};
use tidy_app::demo::DemoPhone;
use tidy_app::engine::{Backend, load_blocking};
use tidy_app::sheet::{Sheet, unchecked, unread_text};
use tidy_core::{
    Cell, DockTile, Layout, Source, Tile, WireFlags, WriteContext, Written, build_payload, validate,
};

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
            out.insert(part);
        }
        if let Some(Value::Array(pages)) = d.get("iconLists") {
            for p in pages {
                item_parts(p.as_array().expect("a folder page"), source, out);
            }
        }
    }
}

/// The payload of an edited Demo draft with a pin, key by key: each top-level key and each item
/// key the payload adds or changes maps to a part, and each part is read or named.
#[test]
fn every_key_the_payload_writes_is_read_or_named() {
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
        .expect("the dictionary form");
    let source = source_dicts(session.base());
    let mut parts = BTreeSet::new();
    for (k, v) in state {
        let part = Written::of_state_key(k)
            .unwrap_or_else(|| panic!("the payload writes top-level key {k} with no part"));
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

/// A part a read shows changes the read; hidden pages, cells and icon dates do not, so a
/// decision cannot bind them and the sheets name them.
#[test]
fn a_read_shows_the_parts_it_claims_and_misses_the_named_ones() {
    type Change = fn(&mut tidy_sim::SimDevice);
    let cases: [(Written, Change); 4] = [
        (Written::Items, common::swap_first_two),
        (Written::HiddenPages, |d| {
            d.state_mut().pages[1].hidden = true;
        }),
        (Written::Cells, move_stack),
        (Written::IconDates, |d| {
            d.state_mut().dock[0].raw.insert(
                "iconModDate".to_owned(),
                Value::Date(std::time::UNIX_EPOCH.into()),
            );
        }),
    ];
    for (part, change) in cases {
        let phone = DemoPhone::new();
        let before = phone.observe();
        phone.edit(change);
        assert_eq!(
            phone.observe() != before,
            part.read_shows(),
            "{part:?}: a read {} it",
            if part.read_shows() { "misses" } else { "shows" }
        );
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
