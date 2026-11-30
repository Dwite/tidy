//! Replay onto a changed base, the cases of the PR 9 review, round 2. Each one put an item
//! somewhere the draft did not, removed another item than the draft did, or showed an item
//! twice, and reported no conflict. Each must come back as a conflict now.
//!
//! The layouts are read from synthetic replies. Separate reads of similar replies give the same
//! page and folder keys, so a list made between two of them replays onto a third.

mod common;

use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use tidy_core::{
    Container, DockTile, Grid, ItemId, Layout, Library, Place, RawReply, Session, Tile, diff,
    replay,
};

use common::{all_ids, display, folders};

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

fn widget(name: &str, size: &str) -> Value {
    dict(&[
        ("elementType", s("widget")),
        ("iconType", s("custom")),
        ("displayIdentifier", s(&format!("com.example.{name}"))),
        ("gridSize", s(size)),
    ])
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

/// Every library item of the layouts: what a caller that kept them would hold.
fn library(layouts: &[&Layout]) -> Library {
    let mut lib = Library::new();
    for l in layouts {
        let from = Library::from_layout(l);
        for id in all_ids(l) {
            if let Some(t) = from.get(&id) {
                lib.insert(t.clone());
            }
        }
    }
    lib
}

/// How many items on screen were read with display id `name`, under any id.
fn shown(l: &Layout, name: &str) -> usize {
    let want = format!("com.example.{name}");
    let is = |raw: &tidy_core::RawDict| raw.get_str("displayIdentifier") == Some(want.as_str());
    let mut n = 0;
    for t in l.dock() {
        match t {
            DockTile::Icon(i) => n += usize::from(is(i.raw())),
            DockTile::Folder(f) => n += f.icons().filter(|i| is(i.raw())).count(),
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            n += match t {
                Tile::Icon(i) => usize::from(is(i.raw())),
                Tile::Folder(f) => f.icons().filter(|i| is(i.raw())).count(),
                Tile::Widget(w) => usize::from(is(w.raw())),
                Tile::Opaque(o) => usize::from(is(o.raw())),
            };
        }
    }
    n
}

/// Review finding 1. The draft moves A out of a folder `[[A],[B],[C]]` to the dock, and puts X
/// beside C, which is folder page 2 once A's page is gone. The phone filled the dock, so A's
/// move does not fit. Without it, folder page 2 is the page of B: X must not go there.
#[test]
fn an_icon_bound_for_a_folder_page_does_not_land_beside_other_icons() {
    let dock = || apps(&["d1", "d2", "d3"]);
    let base = reply(
        dock(),
        vec![vec![
            folder("F", vec![apps(&["a"]), apps(&["b"]), apps(&["c"])]),
            app("x"),
        ]],
    );
    let mut s = read(&base);
    let key = folders(s.layout())[0].key();
    s.move_item(
        &id("a"),
        Place {
            container: Container::Dock,
            index: 3,
        },
    )
    .unwrap();
    s.move_item(
        &id("x"),
        Place {
            container: Container::Folder { key, page: 1 },
            index: 1,
        },
    )
    .unwrap();
    let draft = s.layout().clone();
    let pages: Vec<Vec<ItemId>> = folders(&draft)[0]
        .pages()
        .iter()
        .map(|p| p.icons().map(|i| i.id().clone()).collect())
        .collect();
    assert_eq!(pages, vec![vec![id("b")], vec![id("c"), id("x")]]);

    let mut full = dock();
    full.push(app("d4"));
    let phone = reply(
        full,
        vec![vec![
            folder("F", vec![apps(&["a"]), apps(&["b"]), apps(&["c"])]),
            app("x"),
        ]],
    );
    let (_, conflicts) = s
        .reread_keeping_edits(&phone, grid(), &library(&[&draft]))
        .unwrap();
    let names: Vec<ItemId> = conflicts
        .iter()
        .filter_map(|c| match &c.change {
            tidy_core::Change::Moved { item, .. } => Some(item.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec![id("a"), id("x")], "{conflicts:?}");
    // X stays where the phone has it.
    assert_eq!(s.layout(), s.base());
}

/// Review finding 2. From `[X, A, X, B]` the draft sends the second X to the App Library. The
/// phone put one more X in front. The anonymous id of the second X now names the first X of
/// the draft's base: replay must not take it.
#[test]
fn a_copy_with_an_anonymous_id_is_not_taken_when_the_phone_shows_another_copy() {
    let mut s = read(&reply(vec![], vec![apps(&["x", "a", "x", "b"])]));
    let second = s.layout().pages()[0].tiles()[2].id();
    assert!(matches!(second, ItemId::Anon(_)));
    let icon = s.to_library(&second).unwrap();
    let mut lib = Library::new();
    lib.insert_icon(icon);

    let phone = reply(vec![], vec![apps(&["x", "x", "a", "x", "b"])]);
    let (_, conflicts) = s.reread_keeping_edits(&phone, grid(), &lib).unwrap();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert_eq!(shown(s.layout(), "x"), 3);
    assert_eq!(s.layout(), s.base());
}

/// Review finding 2, second case. The draft brings in an X that the library holds under an
/// anonymous id. The phone shows X now, read with its display id. Replay must not show X twice.
#[test]
fn an_anonymous_item_is_not_brought_in_beside_a_copy_with_a_display_id() {
    let twice = read(&reply(vec![], vec![apps(&["x", "x"])]));
    let Tile::Icon(anon_x) = twice.layout().pages()[0].tiles()[0].clone() else {
        panic!("an icon");
    };
    assert!(matches!(anon_x.id(), ItemId::Anon(_)));

    let mut s = read(&reply(vec![], vec![apps(&["a", "b"])]));
    let page = s.layout().pages()[0].key();
    s.from_library(
        anon_x.clone(),
        Place {
            container: Container::Page(page),
            index: 0,
        },
    )
    .unwrap();
    let mut lib = Library::new();
    lib.insert_icon(anon_x);

    let phone = reply(vec![], vec![apps(&["x", "a", "b"])]);
    let (_, conflicts) = s.reread_keeping_edits(&phone, grid(), &lib).unwrap();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert_eq!(shown(s.layout(), "x"), 1);
}

/// Review finding 3. The list removes widget W. On the phone an app with display id W took the
/// widget's place. The change is about a widget: the app stays.
#[test]
fn removing_a_widget_never_removes_an_app_with_its_display_id() {
    let a = read(&reply(vec![], vec![vec![widget("w", "small"), app("a")]]));
    let b = read(&reply(vec![], vec![vec![app("a")]]));
    let c = read(&reply(vec![], vec![vec![app("w"), app("a")]]));
    let cs = diff(a.layout(), b.layout());
    assert_eq!(cs.len(), 1, "{cs:?}");
    let r = replay(c.layout(), &cs, &Library::new()).unwrap();
    assert_eq!(r.conflicts.len(), 1, "{:?}", r.conflicts);
    assert_eq!(&r.layout, c.layout());
}

/// Review finding 4. The draft renames folder `[A, B]` and moves A out. The phone has the new
/// name already and lost B. With A out, the folder is gone: the rename cannot hold.
#[test]
fn a_rename_of_a_folder_that_ends_empty_is_a_conflict() {
    let mut s = read(&reply(
        vec![],
        vec![vec![folder("Old", vec![apps(&["a", "b"])]), app("c")]],
    ));
    let key = folders(s.layout())[0].key();
    let page = s.layout().pages()[0].key();
    s.rename_folder(key, "New").unwrap();
    s.move_item(
        &id("a"),
        Place {
            container: Container::Page(page),
            index: 2,
        },
    )
    .unwrap();

    let phone = reply(
        vec![],
        vec![vec![folder("New", vec![apps(&["a"])]), app("c")]],
    );
    let (_, conflicts) = s
        .reread_keeping_edits(&phone, grid(), &Library::new())
        .unwrap();
    assert!(
        conflicts
            .iter()
            .any(|c| matches!(c.change, tidy_core::Change::FolderRenamed { .. })),
        "{conflicts:?}"
    );
}

/// Review finding 5. The draft brings three apps in at slots 1, 2 and 4 of `[A, Small,
/// Medium]`. On the phone a large widget took the medium one's place. Y at slot 2 does not fit
/// any more. Without Y, Z fits in its place before the large widget, one slot earlier.
#[test]
fn an_arrival_behind_a_dropped_one_keeps_its_place_before_the_next_item() {
    let a = read(&reply(
        vec![],
        vec![vec![
            app("a"),
            widget("small", "small"),
            widget("medium", "medium"),
        ]],
    ));
    let b = read(&reply(
        vec![],
        vec![vec![
            app("a"),
            app("x"),
            app("y"),
            widget("small", "small"),
            app("z"),
            widget("medium", "medium"),
        ]],
    ));
    assert!(b.layout().read_only().is_none());
    let c = read(&reply(
        vec![],
        vec![vec![
            app("a"),
            widget("small", "small"),
            widget("large", "large"),
        ]],
    ));
    let cs = diff(a.layout(), b.layout());
    assert_eq!(cs.len(), 3, "{cs:?}");
    let r = replay(c.layout(), &cs, &library(&[b.layout()])).unwrap();
    let missed: Vec<ItemId> = r.conflicts.iter().map(|x| subject(&x.change)).collect();
    assert_eq!(missed, vec![id("y")], "{:?}", r.conflicts);
    let tiles: Vec<ItemId> = r.layout.pages()[0].tiles().iter().map(Tile::id).collect();
    assert_eq!(
        tiles,
        vec![id("a"), id("x"), id("small"), id("z"), id("large")]
    );
}

fn subject(c: &tidy_core::Change) -> ItemId {
    match c {
        tidy_core::Change::FromLibrary { item, .. } => item.clone(),
        other => panic!("{other:?}"),
    }
}
