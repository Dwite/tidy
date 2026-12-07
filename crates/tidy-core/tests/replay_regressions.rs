//! Replay onto a changed phone, the cases of the PR 9 review, rounds 3 to 5. The per-change
//! replay put an item somewhere the draft did not, acted on another item than the draft meant, or
//! kept a change whose effect was gone, and reported no conflict. Round 4 found the same in the
//! three-way merge: a moved folder the phone changed, an edit on a page the phone locked, and a
//! dropped part that no change named. Round 5 found a folder the phone made again under its old
//! key that a page still matched by key, and both sides changing a part alike with no conflict,
//! plus gaps in `diff` and `describe`. The merge must give a conflict or the right layout, never
//! the wrong one.
//!
//! The layouts are read from synthetic replies. Separate reads of similar replies give the same
//! page and folder keys, which is how a phone could show a key the draft made.

mod common;

use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use tidy_core::{
    Cell, Change, Conflict, ConflictReason, Container, DockTile, FolderName, Grid, ItemId, Layout,
    Lost, Names, Part, Place, PrivateText, RawReply, ReadOnly, ReplayRefused, Session, Tile, diff,
    replay,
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
    Value::Array(lists).to_writer_binary(&mut bytes).unwrap();
    RawReply::parse(Bytes::from(bytes)).unwrap()
}

fn grid() -> Arc<Grid> {
    Arc::new(Grid::default())
}

fn read(r: &RawReply) -> Session {
    Session::read(r, grid(), &tidy_core::Looks::new())
        .unwrap()
        .0
}

fn id(name: &str) -> ItemId {
    display(&format!("com.example.{name}"))
}

fn apps(names: &[&str]) -> Vec<Value> {
    names.iter().map(|n| app(n)).collect()
}

fn at(container: Container, index: usize) -> Place {
    Place { container, index }
}

/// Read `base`, make the draft with `edit`, then read `phone` keeping the edits.
fn merge(
    base: &RawReply,
    edit: impl FnOnce(&mut Session),
    phone: &RawReply,
) -> (Session, Vec<Conflict>) {
    merge_text(base, edit, phone).0
}

/// [`merge`], and the conflicts as text.
fn merge_text(
    base: &RawReply,
    edit: impl FnOnce(&mut Session),
    phone: &RawReply,
) -> ((Session, Vec<Conflict>), Vec<String>) {
    let mut session = read(base);
    let before = session.layout().clone();
    edit(&mut session);
    let names = Names::for_layouts(&before, session.layout());
    let conflicts = session
        .reread_keeping_edits(phone, grid())
        .unwrap()
        .conflicts;
    let text = conflicts.iter().map(|c| c.describe(&names)).collect();
    ((session, conflicts), text)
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
    assert_eq!(names, [&FolderName::Custom(PrivateText::from("Old"))]);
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

// ---- review round 4 ----------------------------------------------------------------------

/// An item tidy does not model, with no size: the page that holds it locks.
fn unsized_opaque() -> Value {
    dict(&[
        ("elementType", s("appPredictions")),
        ("displayIdentifier", s("com.example.opaque")),
    ])
}

/// Round 4, finding 1. The draft moves `Work[A, B, C]` to the dock. The phone made it
/// `Work[A, Z]` in the same slot, and the re-read keeps the key. The move must not carry the
/// phone's folder to the dock.
#[test]
fn round_4_finding_1_a_moved_folder_the_phone_changed_is_a_conflict() {
    let base = reply(
        vec![],
        vec![vec![folder("Work", vec![apps(&["a", "b", "c"])]), app("p")]],
    );
    let phone = reply(
        vec![],
        vec![vec![folder("Work", vec![apps(&["a", "z"])]), app("p")]],
    );
    let ((s, conflicts), text) = merge_text(
        &base,
        |s| {
            let key = folders(s.layout())[0].key();
            s.move_item(&ItemId::Folder(key), at(Container::Dock, 0))
                .unwrap();
        },
        &phone,
    );
    assert_eq!(
        text,
        [
            "Not applied: Move \"Work\" from page 1, slot 1 to the dock, slot 1: the phone changed \
             page 1 too"
        ]
    );
    let key = folders(s.base())[0].key();
    assert_eq!(
        folders(&read(&base).layout().clone())[0].key(),
        key,
        "the re-read keeps the folder key"
    );
    assert_ne!(conflicts, vec![]);
    assert_eq!(s.layout().dock(), []);
    assert_eq!(s.layout(), s.base());
}

/// Round 4, finding 1, repeated items. The draft moves a folder that holds two copies of an app;
/// the phone changed something elsewhere. The copies may be numbered differently by the read.
#[test]
fn round_4_finding_1_a_moved_folder_with_copies_is_a_conflict_when_the_phone_changed() {
    let base = reply(
        vec![],
        vec![
            vec![folder("Work", vec![apps(&["a", "a"])]), app("p")],
            apps(&["q"]),
        ],
    );
    let phone = reply(
        vec![],
        vec![
            vec![folder("Work", vec![apps(&["a", "a"])]), app("p")],
            apps(&["q", "r"]),
        ],
    );
    let (s, conflicts) = merge(
        &base,
        |s| {
            let key = folders(s.layout())[0].key();
            s.move_item(&ItemId::Folder(key), at(Container::Dock, 0))
                .unwrap();
        },
        &phone,
    );
    assert_ne!(conflicts, vec![]);
    assert_eq!(s.layout().dock(), []);
}

/// Round 4, finding 2. The draft renames a folder. The phone added an item that locks the page
/// of the folder. The locked page must stay as the phone has it, folder name included.
#[test]
fn round_4_finding_2_an_edit_on_a_page_the_phone_locked_is_a_conflict() {
    let base = reply(
        vec![],
        vec![vec![folder("Work", vec![apps(&["a", "b"])]), app("p")]],
    );
    let phone = reply(
        vec![],
        vec![vec![
            folder("Work", vec![apps(&["a", "b"])]),
            app("p"),
            unsized_opaque(),
        ]],
    );
    let ((s, conflicts), text) = merge_text(
        &base,
        |s| {
            let key = folders(s.layout())[0].key();
            s.rename_folder(key, "New").unwrap();
        },
        &phone,
    );
    assert_eq!(
        text,
        ["Not applied: Rename folder \"Work\" to \"New\": the phone locked page 1"]
    );
    assert!(
        s.base().pages()[0].lock().is_some(),
        "the phone locked the page"
    );
    assert_ne!(conflicts, vec![]);
    assert_eq!(s.layout().pages()[0], s.base().pages()[0]);
    let names: Vec<&FolderName> = folders(s.layout()).iter().map(|f| f.name()).collect();
    assert_eq!(names, [&FolderName::Custom(PrivateText::from("Work"))]);
}

/// Round 4, finding 3. The draft takes app A to the App Library and puts back an icon with A's
/// id and slot but another dictionary. The phone adds B to that page. The page changed on both
/// sides, and the draft's change must come back as a conflict.
#[test]
fn round_4_finding_3_a_same_id_replacement_dropped_for_the_phone_is_a_conflict() {
    let base = reply(vec![], vec![apps(&["a", "p"])]);
    let other = {
        let mut a = app("a");
        a.as_dictionary_mut()
            .unwrap()
            .insert("hidden".to_owned(), Value::Boolean(true));
        reply(vec![], vec![vec![a]])
    };
    let replacement = match &read(&other).layout().pages()[0].tiles()[0] {
        Tile::Icon(i) => i.clone(),
        t => panic!("not an icon: {t:?}"),
    };
    let phone = reply(vec![], vec![apps(&["a", "p", "b"])]);
    let ((s, conflicts), text) = merge_text(
        &base,
        |s| {
            s.to_library(&id("a")).unwrap();
            let page = s.layout().pages()[0].key();
            s.from_library(replacement, at(Container::Page(page), 0))
                .unwrap();
        },
        &phone,
    );
    assert_eq!(
        text,
        [
            "Not applied: Put another copy of \"com.example.a\" at page 1, slot 1: the phone \
             changed page 1 too"
        ]
    );
    assert_ne!(conflicts, vec![]);
    assert_eq!(s.layout(), s.base());
}

/// Round 4, finding 3, a folder dictionary edit. The draft's folder dictionary has a key the
/// base's has not, and the phone put an app in the folder. The folder comes from the phone, so
/// the draft's folder must come back as a conflict. Since round 5 a change names the edit; a
/// part no change names is in `round_5_finding_3_a_page_order_both_sides_changed_alike_is_a_lost_part`.
#[test]
fn round_4_finding_3_a_dropped_folder_edit_is_a_conflict() {
    let with = |extra: bool, icons: &[&str]| {
        let mut f = folder("Work", vec![apps(icons)]);
        if extra {
            f.as_dictionary_mut()
                .unwrap()
                .insert("tidyExtra".to_owned(), s("x"));
        }
        reply(vec![], vec![vec![f, app("p")]])
    };
    let base = read(&with(false, &["a", "b"])).layout().clone();
    let draft = read(&with(true, &["a", "b"])).layout().clone();
    let fresh = read(&with(false, &["a", "b", "z"])).layout().clone();
    assert_eq!(folders(&draft)[0].key(), folders(&base)[0].key());
    assert_eq!(folders(&fresh)[0].key(), folders(&base)[0].key());
    let r = replay(&base, &draft, &fresh).unwrap();
    assert_eq!(r.layout, fresh);
    assert_eq!(r.conflicts.len(), 1);
    assert_eq!(
        r.conflicts[0].lost,
        Lost::Change(Change::FolderEdited {
            key: folders(&base)[0].key(),
            at: at(Container::Page(base.pages()[0].key()), 0),
        })
    );
    let names = Names::for_layouts(&base, &draft);
    let text: Vec<String> = r.conflicts.iter().map(|c| c.describe(&names)).collect();
    assert_eq!(
        text,
        [
            "Not applied: Change data tidy does not show of folder \"Work\" at page 1, slot 1: \
             the phone changed folder \"Work\" too"
        ]
    );
    assert_ne!(r.conflicts, vec![]);
}

/// Round 4, finding 5. Two identical locked pages get new keys on every read. A re-read of the
/// same bytes must keep the draft, with no conflict.
#[test]
fn round_4_finding_5_a_reread_of_the_same_bytes_keeps_the_draft() {
    let base = reply(
        vec![],
        vec![vec![s("bare")], vec![s("bare")], apps(&["a", "b"])],
    );
    let mut s = read(&base);
    s.move_item(&id("a"), at(Container::Dock, 0)).unwrap();
    let draft = s.layout().clone();
    let conflicts = s.reread_keeping_edits(&base, grid()).unwrap().conflicts;
    assert_eq!(conflicts, vec![]);
    assert_eq!(s.layout(), &draft);
}

// ---- review round 5 ----------------------------------------------------------------------

/// Read `base`, then re-read `other` from it: pages and folders that match keep their keys.
fn reread(base: &RawReply, other: &RawReply) -> Layout {
    let mut s = read(base);
    s.reread(other, grid()).unwrap();
    s.base().clone()
}

/// `Work[A, B]`, then the given items, on page 1.
fn work_page(icons: &[&str], rest: &[&str]) -> Vec<Value> {
    let mut page = vec![folder("Work", vec![apps(icons)])];
    page.extend(apps(rest));
    page
}

/// Round 5, finding 1. The draft moves `Work[A, B]` from slot 1 to slot 3 of its page. The phone
/// made it `Work[A, Z]` in place, and the re-read keeps the key. A page holds its folders whole,
/// so the page changed on both sides: the move must not put the phone's folder at slot 3.
#[test]
fn round_5_finding_1_a_folder_moved_on_its_page_the_phone_refilled_is_a_conflict() {
    let base = reply(vec![], vec![work_page(&["a", "b"], &["x", "y"])]);
    let phone = reply(vec![], vec![work_page(&["a", "z"], &["x", "y"])]);
    let ((s, conflicts), text) = merge_text(
        &base,
        |s| {
            let key = folders(s.layout())[0].key();
            let page = s.layout().pages()[0].key();
            s.move_item(&ItemId::Folder(key), at(Container::Page(page), 2))
                .unwrap();
        },
        &phone,
    );
    assert_eq!(
        folders(s.base())[0].key(),
        folders(&read(&base).layout().clone())[0].key(),
        "the re-read keeps the folder key"
    );
    assert_eq!(
        text,
        ["Not applied: Reorder \"Work\" on page 1: slot 1 to slot 3: the phone changed page 1 too"]
    );
    assert_ne!(conflicts, vec![]);
    assert_eq!(s.layout(), s.base());
}

/// Round 5, finding 2. The draft puts X beside `Work[A, B]`. The phone made it `Work[A, Z]` under
/// the same key. X must not land beside the phone's folder.
#[test]
fn round_5_finding_2_an_insert_beside_a_folder_the_phone_refilled_is_a_conflict() {
    let base = reply(
        vec![],
        vec![work_page(&["a", "b"], &["p"]), apps(&["x", "q"])],
    );
    let phone = reply(
        vec![],
        vec![work_page(&["a", "z"], &["p"]), apps(&["x", "q"])],
    );
    let (s, conflicts) = merge(
        &base,
        |s| {
            let page = s.layout().pages()[0].key();
            s.move_item(&id("x"), at(Container::Page(page), 1)).unwrap();
        },
        &phone,
    );
    assert_ne!(conflicts, vec![]);
    assert_eq!(s.layout(), s.base());
    assert_eq!(page_ids(s.layout(), 1), [id("x"), id("q")]);
}

/// A reply with `Work[A, B]` and P on page 1, the folder dictionary given `extra` keys and then
/// its keys in `order` when one is set.
fn work_with(extra: &[(&str, Value)], order: Option<&[&str]>) -> RawReply {
    let mut f = folder("Work", vec![apps(&["a", "b"])]);
    let d = f.as_dictionary_mut().unwrap();
    for (k, v) in extra {
        d.insert((*k).to_owned(), v.clone());
    }
    if let Some(order) = order {
        let mut sorted = Dictionary::new();
        for k in order {
            sorted.insert((*k).to_owned(), d.get(k).unwrap().clone());
        }
        *d = sorted;
    }
    reply(vec![], vec![vec![f, app("p")]])
}

/// Round 5, finding 3. The draft and the phone both set a folder field from false to true. Both
/// changed the folder, so it is a conflict even though the two versions are equal.
#[test]
fn round_5_finding_3_a_folder_both_sides_changed_alike_is_a_conflict() {
    let flag = |on: bool| work_with(&[("tidyExtra", Value::Boolean(on))], None);
    let base = read(&flag(false)).layout().clone();
    let draft = reread(&flag(false), &flag(true));
    let fresh = reread(&flag(false), &flag(true));
    assert_eq!(draft, fresh);
    let r = replay(&base, &draft, &fresh).unwrap();
    assert_ne!(r.conflicts, vec![]);
    assert_eq!(r.layout, fresh);
}

/// Round 5, finding 3, a part no change names. The draft and the phone both swap the two pages.
/// The page list changed on both sides: a conflict names it.
#[test]
fn round_5_finding_3_a_page_order_both_sides_changed_alike_is_a_lost_part() {
    let base_reply = reply(vec![], vec![apps(&["a", "b"]), apps(&["c", "d"])]);
    let swapped = reply(vec![], vec![apps(&["c", "d"]), apps(&["a", "b"])]);
    let base = read(&base_reply).layout().clone();
    let draft = reread(&base_reply, &swapped);
    let fresh = reread(&base_reply, &swapped);
    assert_eq!(draft.pages()[0].key(), base.pages()[1].key());
    assert!(diff(&base, &draft).is_empty(), "no change names the order");
    let r = replay(&base, &draft, &fresh).unwrap();
    assert_eq!(
        r.conflicts,
        [Conflict {
            lost: Lost::Part(Part::Pages),
            reason: ConflictReason::BothChanged(Part::Pages),
        }]
    );
    assert_eq!(r.layout, fresh);
}

/// Round 5, finding 4. A folder that differs only in a kept dictionary field, or only in the
/// order of its keys, is an edit of the folder.
#[test]
fn round_5_finding_4_diff_reports_a_folder_field_and_key_order() {
    let plain = work_with(&[], None);
    let base = read(&plain).layout().clone();
    let key = folders(&base)[0].key();
    let page = base.pages()[0].key();
    let edited = Change::FolderEdited {
        key,
        at: at(Container::Page(page), 0),
    };

    let flagged = reread(
        &plain,
        &work_with(&[("tidyExtra", Value::Boolean(true))], None),
    );
    assert_eq!(
        diff(&base, &flagged).changes(),
        std::slice::from_ref(&edited)
    );

    let reordered = reread(
        &plain,
        &work_with(&[], Some(&["listType", "iconLists", "displayName"])),
    );
    assert_ne!(
        folders(&reordered)[0].key_order(),
        folders(&base)[0].key_order()
    );
    assert_eq!(diff(&base, &reordered).changes(), [edited]);

    let names = Names::for_layouts(&base, &flagged);
    assert_eq!(
        diff(&base, &flagged).describe(&names),
        "1. Change data tidy does not show of folder \"Work\" at page 1, slot 1"
    );
}

/// A web clip with no display id, with the given `iconModDate`.
fn dated_clip(date: i64) -> Value {
    let mut c = clip(None);
    c.as_dictionary_mut()
        .unwrap()
        .insert("iconModDate".to_owned(), Value::Integer(date.into()));
    c
}

/// Round 5, finding 5. The phone rewrites `iconModDate` on its own. An anonymous web clip keeps
/// its id when only that changes, and so does a copy of a display id seen twice.
#[test]
fn round_5_finding_5_icon_mod_date_does_not_change_an_anonymous_id() {
    let one = read(&reply(vec![], vec![vec![dated_clip(1), app("p")]]))
        .layout()
        .clone();
    let two = read(&reply(vec![], vec![vec![dated_clip(2), app("p")]]))
        .layout()
        .clone();
    assert_eq!(page_ids(&one, 0), page_ids(&two, 0));
    assert!(diff(&one, &two).is_empty());

    let twice = |date: i64| {
        let mut a = app("a");
        a.as_dictionary_mut()
            .unwrap()
            .insert("iconModDate".to_owned(), Value::Integer(date.into()));
        read(&reply(vec![], vec![vec![a, app("a"), app("p")]]))
            .layout()
            .clone()
    };
    let (one, two) = (twice(1), twice(2));
    assert!(matches!(page_ids(&one, 0)[0], ItemId::Anon(_)));
    assert_eq!(page_ids(&one, 0), page_ids(&two, 0));
    assert!(diff(&one, &two).is_empty());
}

/// Round 5, finding 6. An unpin names the cell in the grid of the layout it came from.
#[test]
fn round_5_finding_6_an_unpin_uses_the_grid_before() {
    let r = reply(vec![], vec![apps(&["a", "b"])]);
    let before = Session::read(&r, grid(), &tidy_core::Looks::new())
        .unwrap()
        .0
        .layout()
        .clone();
    let wide = Arc::new(Grid {
        cols: 5,
        ..Grid::default()
    });
    let after = Session::read(&r, wide, &tidy_core::Looks::new())
        .unwrap()
        .0
        .layout()
        .clone();
    let page = before.pages()[0].key();
    let cell = Cell::new(5).unwrap();
    let names = Names::for_layouts(&before, &after);
    let unpin = Change::Unpinned {
        item: id("a"),
        page,
        cell,
    };
    assert_eq!(
        unpin.describe(&names),
        "Unpin \"com.example.a\" from row 2, column 2 of page 1"
    );
    let pin = Change::Pinned {
        item: id("a"),
        page,
        cell,
    };
    assert_eq!(
        pin.describe(&names),
        "Pin \"com.example.a\" to row 2, column 1 of page 1"
    );
}

/// Round 6, finding 3. The phone rewrites `iconModDate` at any depth: in a stack's element, and
/// deeper in an item tidy does not model. That is no phone change, so the user's reorder of the
/// page is kept.
#[test]
fn round_6_finding_3_a_nested_icon_mod_date_is_no_phone_change() {
    let page = |n: u64| {
        let date = common::dates::portable_date(1_700_000_000, n);
        let element = dict(&[
            ("uniqueIdentifier", s("el1")),
            ("iconModDate", date.clone()),
        ]);
        let stack = dict(&[
            ("elementType", s("widget")),
            ("iconType", s("custom")),
            ("displayIdentifier", s("com.example.stack")),
            ("gridSize", s("medium")),
            ("elements", Value::Array(vec![element])),
        ]);
        let deep = dict(&[(
            "config",
            dict(&[("parts", Value::Array(vec![dict(&[("iconModDate", date)])]))]),
        )]);
        let opaque = dict(&[
            ("elementType", s("appPredictions")),
            ("displayIdentifier", s("com.example.opaque")),
            ("gridSize", s("small")),
            ("extra", deep),
        ]);
        vec![app("a"), app("b"), stack, opaque]
    };
    let base = reply(vec![], vec![page(1)]);
    let (session, conflicts) = merge(
        &base,
        |s| {
            let p = s.layout().pages()[0].key();
            s.move_item(&id("b"), at(Container::Page(p), 0)).unwrap();
        },
        &reply(vec![], vec![page(2)]),
    );
    assert_eq!(conflicts, vec![]);
    assert_eq!(page_ids(session.layout(), 0)[..2], [id("b"), id("a")]);
    assert_ne!(
        session.base(),
        &read(&base).layout().clone(),
        "the dates differ"
    );
}

/// Round 6, finding 3. The phone adds `iconModDate` to a folder's dictionary and to an icon in
/// it. The folder's key order changes only by that key, so the user's move of the folder on its
/// page is kept.
#[test]
fn round_6_finding_3_icon_mod_date_in_a_folder_is_no_phone_change() {
    let work = |dated: bool| {
        let mut inner = app("c");
        let mut f = folder("Work", vec![vec![]]);
        if dated {
            let date = common::dates::portable_date(1_700_000_000, 5);
            inner
                .as_dictionary_mut()
                .unwrap()
                .insert("iconModDate".to_owned(), date.clone());
            f.as_dictionary_mut()
                .unwrap()
                .insert("iconModDate".to_owned(), date);
        }
        let lists = f.as_dictionary_mut().unwrap().get_mut("iconLists").unwrap();
        *lists = Value::Array(vec![Value::Array(vec![inner])]);
        vec![app("a"), f]
    };
    let (session, conflicts) = merge(
        &reply(vec![], vec![work(false)]),
        |s| {
            let p = s.layout().pages()[0].key();
            let key = folders(s.layout())[0].key();
            s.move_item(&ItemId::Folder(key), at(Container::Page(p), 0))
                .unwrap();
        },
        &reply(vec![], vec![work(true)]),
    );
    assert_eq!(conflicts, vec![]);
    assert!(matches!(
        page_ids(session.layout(), 0)[0],
        ItemId::Folder(_)
    ));
}

/// An entry decode does not model: a list that holds `{stable: "user value"}`.
fn nested() -> Value {
    Value::Array(vec![dict(&[("stable", s("user value"))])])
}

/// Round 8, finding 2. Base and fresh: dock `[A]`, page `[B]`. The draft is a read whose dock
/// also holds a nested list: decode keeps the dock's raw entries and makes the draft view-only.
/// `diff` saw only the modeled tiles and was empty, and `replay` returned `fresh` with no
/// conflict: the user's dock content was dropped without a word.
#[test]
fn round_8_an_unmodeled_dock_change_is_named_and_refused() {
    let base = read(&reply(vec![app("a")], vec![apps(&["b"])]))
        .layout()
        .clone();
    let draft = read(&reply(vec![app("a"), nested()], vec![apps(&["b"])]))
        .layout()
        .clone();
    assert_eq!(draft.read_only(), Some(&ReadOnly::DockDoesNotFitModel));
    assert_eq!(diff(&base, &draft).changes(), &[Change::DockEdited]);
    assert_eq!(diff(&draft, &base).changes(), &[Change::DockEdited]);
    assert_eq!(
        diff(&base, &draft).describe(&Names::for_layouts(&base, &draft)),
        "1. Change data tidy does not show in the dock"
    );
    let fresh = base.clone();
    assert_eq!(
        replay(&base, &draft, &fresh),
        Err(ReplayRefused::Draft(ReadOnly::DockDoesNotFitModel))
    );
    assert_eq!(
        replay(&draft, &base, &fresh),
        Err(ReplayRefused::Base(ReadOnly::DockDoesNotFitModel))
    );
}

/// Round 8, finding 2, in a folder. A nested list in a folder on a page locks the page and keeps
/// its raw entries: the page is edited, and a draft that changed it keeps it only when the
/// phone did not.
#[test]
fn round_8_an_unmodeled_folder_change_is_named_with_its_page() {
    let plain = || folder("F", vec![apps(&["c", "d"])]);
    let base = read(&reply(vec![app("a")], vec![vec![app("b"), plain()]]))
        .layout()
        .clone();
    let draft = read(&reply(
        vec![app("a")],
        vec![vec![
            app("b"),
            folder("F", vec![vec![app("c"), app("d"), nested()]]),
        ]],
    ))
    .layout()
    .clone();
    assert!(draft.pages()[0].lock().is_some());
    let p = draft.pages()[0].key();
    assert!(
        diff(&base, &draft)
            .iter()
            .any(|c| *c == Change::PageEdited { key: p, index: 0 })
    );
    let r = replay(&base, &draft, &draft).unwrap();
    assert_eq!(r.layout, draft);
}
