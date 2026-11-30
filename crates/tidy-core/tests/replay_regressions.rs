//! Replay onto a changed phone, the cases of the PR 9 review, round 3. The per-change replay put
//! an item somewhere the draft did not, acted on another item than the draft meant, or kept a
//! change whose effect was gone, and reported no conflict. The three-way merge must give a
//! conflict or the right layout, never the wrong one.
//!
//! The layouts are read from synthetic replies. Separate reads of similar replies give the same
//! page and folder keys, which is how a phone could show a key the draft made.

mod common;

use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use tidy_core::{
    Cell, Conflict, ConflictReason, Container, DockTile, FolderName, Grid, ItemId, Layout, Part,
    Place, RawReply, Session, Tile, replay,
};

use common::{display, folders};

fn dict(pairs: &[(&str, Value)]) -> Value {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.insert((*k).to_owned(), v.clone());
    }
    Value::Dictionary(d)
}

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn app(name: &str) -> Value {
    let id = format!("com.example.{name}");
    dict(&[("bundleIdentifier", s(&id)), ("displayIdentifier", s(&id))])
}

/// A web clip. Without a display id the read gives it an anonymous id.
fn clip(name: Option<&str>) -> Value {
    let url = ("webClipURL", s("https://example.invalid/"));
    match name {
        Some(n) => dict(&[("displayIdentifier", s(&format!("com.example.{n}"))), url]),
        None => dict(&[url]),
    }
}

fn folder(name: &str, pages: Vec<Vec<Value>>) -> Value {
    dict(&[
        ("displayName", s(name)),
        ("listType", s("folder")),
        (
            "iconLists",
            Value::Array(pages.into_iter().map(Value::Array).collect()),
        ),
    ])
}

/// The dock, then the pages.
fn reply(dock: Vec<Value>, pages: Vec<Vec<Value>>) -> RawReply {
    let mut lists = vec![Value::Array(dock)];
    lists.extend(pages.into_iter().map(Value::Array));
    let mut bytes = Vec::new();
    Value::Array(lists).to_writer_xml(&mut bytes).unwrap();
    RawReply::parse(Bytes::from(bytes)).unwrap()
}

fn grid() -> Arc<Grid> {
    Arc::new(Grid::default())
}

fn read(r: &RawReply) -> Session {
    Session::read(r, grid()).unwrap().0
}

fn id(name: &str) -> ItemId {
    display(&format!("com.example.{name}"))
}

fn apps(names: &[&str]) -> Vec<Value> {
    names.iter().map(|n| app(n)).collect()
}

fn at(container: Container, index: u8) -> Place {
    Place { container, index }
}

/// Read `base`, make the draft with `edit`, then read `phone` keeping the edits.
fn merge(
    base: &RawReply,
    edit: impl FnOnce(&mut Session),
    phone: &RawReply,
) -> (Session, Vec<Conflict>) {
    let mut session = read(base);
    edit(&mut session);
    let (_, conflicts) = session.reread_keeping_edits(phone, grid()).unwrap();
    (session, conflicts)
}

fn dock_ids(l: &Layout) -> Vec<ItemId> {
    l.dock().iter().map(DockTile::id).collect()
}

fn page_ids(l: &Layout, i: usize) -> Vec<ItemId> {
    l.pages()[i].tiles().iter().map(Tile::id).collect()
}

/// Finding 1. Two copies of a web clip without a display id, `[X0, A, X1, B, C]`. The draft moves
/// the first copy to the dock; the phone deletes that copy, so the read numbers the survivor as
/// the first copy. Replay must not move the survivor.
#[test]
fn finding_1_an_anonymous_copy_renumbered_by_the_phone_is_not_moved() {
    let base = reply(
        vec![],
        vec![vec![clip(None), app("a"), clip(None), app("b"), app("c")]],
    );
    let phone = reply(vec![], vec![vec![app("a"), clip(None), app("b"), app("c")]]);
    let (s, conflicts) = merge(
        &base,
        |s| {
            let first = s.layout().pages()[0].tiles()[0].id();
            s.move_item(&first, at(Container::Dock, 0)).unwrap();
        },
        &phone,
    );
    assert_ne!(conflicts, vec![]);
    assert_eq!(s.layout(), s.base());
    assert_eq!(s.layout().dock(), []);
    assert_eq!(s.layout().pages()[0].tiles().len(), 4);
}

/// Finding 2. The draft puts X in the dock between A and B; the phone put Z in front. The dock
/// changed on both sides: X must not land between Z and A.
#[test]
fn finding_2_a_dock_insert_beside_a_phone_insert_is_a_conflict() {
    let base = reply(apps(&["a", "b"]), vec![apps(&["x", "p"])]);
    let phone = reply(apps(&["z", "a", "b"]), vec![apps(&["x", "p"])]);
    let (s, conflicts) = merge(
        &base,
        |s| {
            s.move_item(&id("x"), at(Container::Dock, 1)).unwrap();
        },
        &phone,
    );
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].reason, ConflictReason::BothChanged(Part::Dock));
    assert_eq!(dock_ids(s.layout()), [id("z"), id("a"), id("b")]);
    assert_eq!(page_ids(s.layout(), 0), [id("x"), id("p")]);
}

/// Finding 3. The draft puts X beside A in folder `[[A], [B, C]]`; the phone swapped A for Z.
/// X must not land beside Z.
#[test]
fn finding_3_an_icon_for_a_folder_page_the_phone_replaced_is_a_conflict() {
    let base = reply(
        vec![],
        vec![vec![
            folder("F", vec![apps(&["a"]), apps(&["b", "c"])]),
            app("x"),
        ]],
    );
    let phone = reply(
        vec![],
        vec![vec![
            folder("F", vec![apps(&["z"]), apps(&["b", "c"])]),
            app("x"),
        ]],
    );
    let (s, conflicts) = merge(
        &base,
        |s| {
            let key = folders(s.layout())[0].key();
            s.move_item(&id("x"), at(Container::Folder { key, page: 0 }, 1))
                .unwrap();
        },
        &phone,
    );
    assert_ne!(conflicts, vec![]);
    assert_eq!(s.layout(), s.base());
    let f = folders(s.layout())[0];
    let first: Vec<ItemId> = f.pages()[0].icons().map(|i| i.id().clone()).collect();
    assert_eq!(first, [id("z")]);
}

/// Finding 4. The draft pins app A; the phone replaced it with a web clip that has A's display
/// id. The pin must not go to the web clip.
#[test]
fn finding_4_a_pin_does_not_go_to_a_replacement_item() {
    let base = reply(vec![], vec![apps(&["a", "b"])]);
    let phone = reply(vec![], vec![vec![clip(Some("a")), app("b")]]);
    let (s, conflicts) = merge(
        &base,
        |s| {
            s.pin(&id("a"), Cell::new(5).unwrap()).unwrap();
        },
        &phone,
    );
    assert_eq!(conflicts.len(), 1);
    assert!(s.layout().pages()[0].pins().is_empty());
    assert_eq!(s.layout(), s.base());
}

/// Finding 5. The draft renames folder `Old[A, B, C]`; the phone dissolved it and made
/// `Old[A, Z]`, which the re-read may give the old key. The rename must not go to the new folder.
#[test]
fn finding_5_a_rename_does_not_go_to_a_folder_the_phone_made_again() {
    let base = reply(
        vec![],
        vec![vec![folder("Old", vec![apps(&["a", "b", "c"])]), app("p")]],
    );
    let phone = reply(
        vec![],
        vec![vec![
            folder("Old", vec![apps(&["a", "z"])]),
            app("b"),
            app("c"),
            app("p"),
        ]],
    );
    let (s, conflicts) = merge(
        &base,
        |s| {
            let key = folders(s.layout())[0].key();
            s.rename_folder(key, "New").unwrap();
        },
        &phone,
    );
    assert_eq!(conflicts.len(), 1);
    let names: Vec<&FolderName> = folders(s.layout()).iter().map(|f| f.name()).collect();
    assert_eq!(names, [&FolderName::Custom(Arc::from("Old"))]);
}

/// Finding 6, folders. The draft makes folder "Draft"; a phone read made elsewhere shows a folder
/// "Other" under the same key. The new folder must not take the phone's folder.
#[test]
fn finding_6_a_new_folder_over_a_phone_folder_with_its_key_is_a_conflict() {
    let base_reply = reply(vec![], vec![apps(&["a", "b", "c"])]);
    let mut s = read(&base_reply);
    let base = s.layout().clone();
    s.create_folder(&id("a"), &id("b"), "Draft").unwrap();
    let draft = s.layout().clone();
    let made = folders(&draft)[0].key();
    let fresh = read(&reply(
        vec![],
        vec![vec![folder("Other", vec![apps(&["y", "z"])]), app("c")]],
    ))
    .layout()
    .clone();
    assert_eq!(folders(&fresh)[0].key(), made, "the phone shows the key");
    let r = replay(&base, &draft, &fresh).unwrap();
    assert_ne!(r.conflicts, vec![]);
    assert_eq!(r.layout, fresh);
}

/// Finding 6, pages. The draft moves C to a new page; a phone read made elsewhere has a page
/// under that key with other items. The new page must not vanish while the move is reported as
/// kept, and must not take the phone's page.
#[test]
fn finding_6_a_new_page_over_a_phone_page_with_its_key_is_a_conflict() {
    let mut s = read(&reply(vec![], vec![apps(&["a", "b", "c"])]));
    let base = s.layout().clone();
    s.move_to_new_page(&id("c"), 1).unwrap();
    let draft = s.layout().clone();
    let fresh = read(&reply(vec![], vec![apps(&["a", "b", "c"]), apps(&["q"])]))
        .layout()
        .clone();
    assert_eq!(fresh.pages()[1].key(), draft.pages()[1].key());
    let r = replay(&base, &draft, &fresh).unwrap();
    assert_ne!(r.conflicts, vec![]);
    assert_eq!(r.layout, fresh);
}

/// Finding 6, pages through a session. The draft moves C to a new page and the phone removed a
/// page. The page list changed on both sides.
#[test]
fn finding_6_a_new_page_when_the_phone_removed_one_is_a_conflict() {
    let base = reply(vec![], vec![apps(&["a", "b", "c"]), apps(&["d"])]);
    let phone = reply(vec![], vec![apps(&["a", "b", "c"])]);
    let (s, conflicts) = merge(
        &base,
        |s| {
            s.move_to_new_page(&id("c"), 1).unwrap();
        },
        &phone,
    );
    assert_ne!(conflicts, vec![]);
    assert_eq!(s.layout(), s.base());
}

/// Finding 7. A change list could name contradictory places (make folder F at dock 3 and move F
/// to dock 0). Replay now takes the draft layout, which holds F in one place only: the merge
/// keeps it where the draft has it.
#[test]
fn finding_7_the_draft_layout_names_one_place_per_item() {
    let base = reply(
        apps(&["a", "b"]),
        vec![apps(&["c", "d", "e"]), apps(&["f"])],
    );
    let phone = reply(
        apps(&["a", "b"]),
        vec![apps(&["c", "d", "e"]), apps(&["f", "g"])],
    );
    let (s, conflicts) = merge(
        &base,
        |s| {
            s.move_item(&id("c"), at(Container::Dock, 2)).unwrap();
            s.create_folder(&id("d"), &id("c"), "F").unwrap();
            let key = folders(s.layout())[0].key();
            s.move_item(&ItemId::Folder(key), at(Container::Dock, 0))
                .unwrap();
        },
        &phone,
    );
    assert_eq!(conflicts, vec![]);
    let l = s.layout();
    let key = folders(l)[0].key();
    assert_eq!(dock_ids(l), [ItemId::Folder(key), id("a"), id("b")]);
    assert_eq!(page_ids(l, 0), [id("e")]);
    assert_eq!(page_ids(l, 1), [id("f"), id("g")]);
}
