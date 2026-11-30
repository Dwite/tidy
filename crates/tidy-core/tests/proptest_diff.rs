//! O§13 invariant 3, and the different-base case of `replay` (PR 4, PR 6 review).
//!
//! 3. Diff-apply identity: replaying `diff(a, b)` on `a` gives `b`, with no conflict. `diff(a, a)`
//!    is empty. The list does not depend on its order, and replaying it on `b` changes nothing.
//!
//! Different base: `diff(a, b)` replayed on a layout `c` that went its own way from `a`. Replay
//! never fails on such a base, applies what still applies, and every change it does not apply is
//! one of the list's own, with a reason. Locked pages stay as they were, items that no change
//! names stay in their containers, and an applied change has its effect.
//!
//! Different base, after a re-read: the phone `c` is the reply of `a` with random edits of its
//! own (items gone, copied, brought in from the library, folder pages gone, pages, folder pages
//! and the dock filled, folders renamed, widgets replaced by an app with their display id), read
//! with `Session::reread_keeping_edits`. A copied app has an anonymous id on every copy. On top
//! of the checks above: replay never puts an app on screen that is there already, an applied
//! change puts its item no later than its slot and on the folder page it names, and a change
//! dropped for a full dock or folder page does not fit with the rest.
//!
//! Postconditions, on both different-base cases: every change that replay applied holds on the
//! result, checked against the draft `b` itself and not against the fields of the change. A
//! change that does not hold must be a conflict. See `check_postconditions`.
//!
//! The different-base states also hold copies of one app (`Shape::Twin`): decode gives each copy
//! an anonymous id. The library holds an app under an anonymous id too, that the phone may show
//! under its display id.
//!
//! States are synthetic (`tests/common/synth.rs`) and go through `decode`, so locked pages and
//! view-only layouts come up. `b` and `c` come from random edits on one `Session`, so no page or
//! folder key is made twice. A few apps start in the App Library, so `FromLibrary` comes up.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use bytes::Bytes;
use plist::Value;
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, TestCaseError};
use tidy_core::{
    Cell, Change, ChangeSet, ConflictReason, Container, DockTile, EditError, Folder, FolderKey,
    Grid, Icon, ItemId, ItemKind, Layout, LayoutError, Library, Names, PageKey, Place, RawReply,
    Replayed, Session, Tile, diff, replay,
};

use common::synth::{Shape, state, value};
use common::{all_ids, folders, read_layout};

// ---- generators --------------------------------------------------------------------------

/// `twins` adds copies of an app: replay onto the layout they came from may report them.
fn arb_shape(twins: bool) -> impl Strategy<Value = Shape> {
    prop_oneof![
        14 => Just(Shape::App),
        1 => Just(Shape::Offloaded),
        1 => Just(Shape::WebClip),
        1 => Just(Shape::WebApp),
        1 => Just(Shape::Widget("small")),
        1 => Just(Shape::Widget("medium")),
        1 => Just(Shape::Stack),
        3 => prop::collection::vec(1usize..8, 1..5).prop_map(Shape::Folder),
        u32::from(twins) * 2 => Just(Shape::Twin),
    ]
}

/// A page of shapes. About one page in six holds an item that locks it.
fn arb_page(twins: bool) -> impl Strategy<Value = Vec<Shape>> {
    (
        prop::collection::vec(arb_shape(twins), 0..12),
        0u8..18,
        any::<prop::sample::Index>(),
    )
        .prop_map(|(mut p, k, at)| {
            let breaker = match k {
                0 | 1 => Shape::OpaqueUnsized,
                2 => Shape::Bare,
                _ => return p,
            };
            p.insert(at.index(p.len() + 1), breaker);
            p
        })
}

fn arb_state() -> impl Strategy<Value = (Vec<Shape>, Vec<Vec<Shape>>)> {
    arb_state_with(false)
}

fn arb_state_with(twins: bool) -> impl Strategy<Value = (Vec<Shape>, Vec<Vec<Shape>>)> {
    (
        prop::collection::vec(
            prop_oneof![
                12 => Just(Shape::App),
                2 => prop::collection::vec(1usize..5, 1..4).prop_map(Shape::Folder),
                u32::from(twins) => Just(Shape::Twin),
            ],
            0..5,
        ),
        prop::collection::vec(arb_page(twins), 1..7),
    )
}

#[derive(Clone, Debug)]
enum Op {
    Move {
        item: usize,
        cont: usize,
        index: u8,
    },
    /// A move of a folder, so that a folder moves while its icons leave it.
    MoveFolder {
        folder: usize,
        cont: usize,
        index: u8,
    },
    NewPage {
        item: usize,
        index: u8,
    },
    ToLibrary {
        item: usize,
    },
    FromLibrary {
        slot: usize,
        cont: usize,
        index: u8,
    },
    FromLibraryNewPage {
        slot: usize,
        index: u8,
    },
    CreateFolder {
        dragged: usize,
        onto: usize,
    },
    Rename {
        folder: usize,
        to: u8,
    },
    Dissolve {
        folder: usize,
    },
    Pin {
        item: usize,
        cell: u8,
    },
    Unpin {
        item: usize,
    },
}

fn arb_index() -> impl Strategy<Value = u8> {
    prop_oneof![8 => 0u8..6, 1 => 0u8..32]
}

fn arb_op() -> impl Strategy<Value = Op> {
    let n = 0usize..200;
    prop_oneof![
        8 => (n.clone(), n.clone(), arb_index()).prop_map(|(item, cont, index)| Op::Move { item, cont, index }),
        2 => (n.clone(), n.clone(), arb_index()).prop_map(|(folder, cont, index)| Op::MoveFolder { folder, cont, index }),
        2 => (n.clone(), arb_index()).prop_map(|(item, index)| Op::NewPage { item, index }),
        3 => n.clone().prop_map(|item| Op::ToLibrary { item }),
        3 => (n.clone(), n.clone(), arb_index()).prop_map(|(slot, cont, index)| Op::FromLibrary { slot, cont, index }),
        1 => (n.clone(), arb_index()).prop_map(|(slot, index)| Op::FromLibraryNewPage { slot, index }),
        3 => (n.clone(), n.clone()).prop_map(|(dragged, onto)| Op::CreateFolder { dragged, onto }),
        2 => (n.clone(), 0u8..3).prop_map(|(folder, to)| Op::Rename { folder, to }),
        2 => n.clone().prop_map(|folder| Op::Dissolve { folder }),
        3 => (n.clone(), 0u8..32).prop_map(|(item, cell)| Op::Pin { item, cell }),
        1 => n.prop_map(|item| Op::Unpin { item }),
    ]
}

fn arb_ops() -> impl Strategy<Value = Vec<Op>> {
    prop::collection::vec(arb_op(), 0..14)
}

/// An edit made on the phone, on the reply's plist. Numbers pick an item or a container.
#[derive(Clone, Debug)]
enum PhoneEdit {
    Remove {
        item: usize,
    },
    /// An icon in a folder goes: a folder can lose its icons on the phone.
    RemoveInFolder {
        item: usize,
    },
    /// A second copy of an item: the read gives both an anonymous id.
    Copy {
        item: usize,
        cont: usize,
        index: usize,
    },
    /// An app of the library, `com.example.lib1` to `lib3`.
    Library {
        app: usize,
        cont: usize,
        index: usize,
    },
    /// New apps at the end of a container: a full page or folder page comes up.
    Fill {
        cont: usize,
        count: usize,
    },
    DropFolderPage {
        cont: usize,
    },
    /// A widget or a stack is replaced by an app with its display id.
    WidgetToApp {
        item: usize,
    },
    /// A folder gets one of the names the draft's renames use.
    RenameFolder {
        folder: usize,
        to: usize,
    },
    /// New apps at the end of the dock: a move to the dock no longer fits.
    FillDock {
        count: usize,
    },
}

fn arb_phone_edit() -> impl Strategy<Value = PhoneEdit> {
    let n = 0usize..200;
    prop_oneof![
        3 => n.clone().prop_map(|item| PhoneEdit::Remove { item }),
        3 => n.clone().prop_map(|item| PhoneEdit::RemoveInFolder { item }),
        3 => (n.clone(), n.clone(), 0usize..12).prop_map(|(item, cont, index)| PhoneEdit::Copy { item, cont, index }),
        3 => (0usize..=LIBRARY_APPS, n.clone(), 0usize..12).prop_map(|(app, cont, index)| PhoneEdit::Library { app, cont, index }),
        2 => (n.clone(), 1usize..12).prop_map(|(cont, count)| PhoneEdit::Fill { cont, count }),
        2 => n.clone().prop_map(|cont| PhoneEdit::DropFolderPage { cont }),
        2 => n.clone().prop_map(|item| PhoneEdit::WidgetToApp { item }),
        2 => (n, 0usize..3).prop_map(|(folder, to)| PhoneEdit::RenameFolder { folder, to }),
        2 => (1usize..3).prop_map(|count| PhoneEdit::FillDock { count }),
    ]
}

fn arb_phone_edits() -> impl Strategy<Value = Vec<PhoneEdit>> {
    prop::collection::vec(arb_phone_edit(), 0..8)
}

// ---- the library and the phone -----------------------------------------------------------

const LIBRARY_APPS: usize = 3;

fn app_dict(id: &str) -> Value {
    let mut d = plist::Dictionary::new();
    d.insert("bundleIdentifier".to_owned(), Value::String(id.to_owned()));
    d.insert("displayIdentifier".to_owned(), Value::String(id.to_owned()));
    Value::Dictionary(d)
}

/// The names the draft's renames use (see `run`).
const NAMES: [&str; 3] = ["Alpha", "Beta", ""];

/// Apps in the App Library and not on screen, as a read gives them: `com.example.lib1` and on,
/// and `com.example.lib4` under an anonymous id, as a read of a screen that showed it twice
/// gives it.
fn library_icons() -> Vec<Icon> {
    let mut apps: Vec<Value> = (1..=LIBRARY_APPS)
        .map(|k| app_dict(&format!("com.example.lib{k}")))
        .collect();
    let twin = app_dict(&format!("com.example.lib{}", LIBRARY_APPS + 1));
    apps.extend([twin.clone(), twin]);
    let mut bytes = Vec::new();
    Value::Array(vec![Value::Array(vec![]), Value::Array(apps)])
        .to_writer_xml(&mut bytes)
        .unwrap();
    let (l, _) = read_layout(&RawReply::parse(Bytes::from(bytes)).unwrap()).unwrap();
    l.pages()[0]
        .tiles()
        .iter()
        .take(LIBRARY_APPS + 1)
        .filter_map(|t| match t {
            Tile::Icon(i) => Some(i.clone()),
            _ => None,
        })
        .collect()
}

/// A list of the reply: a top-level list (the dock, a page), or a page of a folder in one.
type ListPath = (usize, Option<(usize, usize)>);

fn list_paths(v: &Value) -> Vec<ListPath> {
    let mut out = Vec::new();
    for (t, top) in v.as_array().into_iter().flatten().enumerate() {
        out.push((t, None));
        for (slot, item) in top.as_array().into_iter().flatten().enumerate() {
            let lists = item
                .as_dictionary()
                .and_then(|d| d.get("iconLists"))
                .and_then(Value::as_array);
            for page in 0..lists.map_or(0, Vec::len) {
                out.push((t, Some((slot, page))));
            }
        }
    }
    out
}

fn list_mut(v: &mut Value, (t, inner): ListPath) -> Option<&mut Vec<Value>> {
    let top = v.as_array_mut()?.get_mut(t)?.as_array_mut()?;
    match inner {
        None => Some(top),
        Some((slot, page)) => top
            .get_mut(slot)?
            .as_dictionary_mut()?
            .get_mut("iconLists")?
            .as_array_mut()?
            .get_mut(page)?
            .as_array_mut(),
    }
}

fn items(v: &Value) -> Vec<(ListPath, usize)> {
    let mut out = Vec::new();
    for path in list_paths(v) {
        let mut copy = v.clone();
        let n = list_mut(&mut copy, path).map_or(0, |l| l.len());
        out.extend((0..n).map(|i| (path, i)));
    }
    out
}

/// The phone after its own edits: the plist of `a` with `edits` applied.
fn phone(v: &Value, edits: &[PhoneEdit]) -> RawReply {
    let mut v = v.clone();
    let mut fresh = 0;
    for e in edits {
        let paths = list_paths(&v);
        let all = items(&v);
        match e {
            PhoneEdit::Remove { item } => {
                if let Some((path, i)) = pick(&all, *item) {
                    list_mut(&mut v, path).unwrap().remove(i);
                }
            }
            PhoneEdit::RemoveInFolder { item } => {
                let inside: Vec<(ListPath, usize)> =
                    all.into_iter().filter(|(p, _)| p.1.is_some()).collect();
                if let Some((path, i)) = pick(&inside, *item) {
                    list_mut(&mut v, path).unwrap().remove(i);
                }
            }
            PhoneEdit::Copy { item, cont, index } => {
                if let (Some((path, i)), Some(to)) = (pick(&all, *item), pick(&paths, *cont)) {
                    let it = list_mut(&mut v, path).unwrap()[i].clone();
                    let is_folder = it
                        .as_dictionary()
                        .is_some_and(|d| d.contains_key("iconLists"));
                    if !is_folder {
                        let l = list_mut(&mut v, to).unwrap();
                        l.insert((*index).min(l.len()), it);
                    }
                }
            }
            PhoneEdit::Library { app, cont, index } => {
                if let Some(to) = pick(&paths, *cont) {
                    let l = list_mut(&mut v, to).unwrap();
                    let it = app_dict(&format!("com.example.lib{}", app + 1));
                    l.insert((*index).min(l.len()), it);
                }
            }
            PhoneEdit::Fill { cont, count } => {
                if let Some(to) = pick(&paths, *cont) {
                    let l = list_mut(&mut v, to).unwrap();
                    for _ in 0..*count {
                        fresh += 1;
                        l.push(app_dict(&format!("com.example.new{fresh}")));
                    }
                }
            }
            PhoneEdit::DropFolderPage { cont } => {
                let inner: Vec<ListPath> = paths.into_iter().filter(|p| p.1.is_some()).collect();
                if let Some((t, Some((slot, page)))) = pick(&inner, *cont) {
                    let top = v.as_array_mut().unwrap()[t].as_array_mut().unwrap();
                    let lists = top[slot]
                        .as_dictionary_mut()
                        .unwrap()
                        .get_mut("iconLists")
                        .unwrap()
                        .as_array_mut()
                        .unwrap();
                    lists.remove(page);
                }
            }
            PhoneEdit::WidgetToApp { item } => {
                let widgets = matching(&v, all, |d| {
                    d.get("elementType").and_then(Value::as_string) == Some("widget")
                });
                if let Some((path, i)) = pick(&widgets, *item) {
                    let l = list_mut(&mut v, path).unwrap();
                    let id = l[i]
                        .as_dictionary()
                        .and_then(|d| d.get("displayIdentifier"))
                        .and_then(Value::as_string)
                        .unwrap()
                        .to_owned();
                    l[i] = app_dict(&id);
                }
            }
            PhoneEdit::RenameFolder { folder, to } => {
                let fs = matching(&v, all, |d| d.contains_key("iconLists"));
                if let Some((path, i)) = pick(&fs, *folder)
                    && let Some(d) = list_mut(&mut v, path).unwrap()[i].as_dictionary_mut()
                {
                    d.insert(
                        "displayName".to_owned(),
                        Value::String(NAMES[*to].to_owned()),
                    );
                }
            }
            PhoneEdit::FillDock { count } => {
                if let Some(l) = list_mut(&mut v, (0, None)) {
                    for _ in 0..*count {
                        fresh += 1;
                        l.push(app_dict(&format!("com.example.new{fresh}")));
                    }
                }
            }
        }
    }
    let mut bytes = Vec::new();
    v.to_writer_xml(&mut bytes).unwrap();
    RawReply::parse(Bytes::from(bytes)).unwrap()
}

/// The items of `all` that are dictionaries for which `pred` holds.
fn matching(
    v: &Value,
    all: Vec<(ListPath, usize)>,
    pred: impl Fn(&plist::Dictionary) -> bool,
) -> Vec<(ListPath, usize)> {
    all.into_iter()
        .filter(|(p, i)| {
            let mut copy = v.clone();
            list_mut(&mut copy, *p)
                .and_then(|l| l.get(*i))
                .and_then(Value::as_dictionary)
                .is_some_and(&pred)
        })
        .collect()
}

// ---- running edits -----------------------------------------------------------------------

fn pick<T: Clone>(v: &[T], i: usize) -> Option<T> {
    (!v.is_empty()).then(|| v[i % v.len()].clone())
}

fn containers(l: &Layout) -> Vec<Container> {
    let mut v = vec![Container::Dock];
    v.extend(l.pages().iter().map(|p| Container::Page(p.key())));
    for f in folders(l) {
        for page in 0..=f.pages().len() {
            v.push(Container::Folder {
                key: f.key(),
                page: u8::try_from(page).unwrap(),
            });
        }
    }
    v
}

/// Run `ops` on the session. An op that fails changes nothing. `library` holds the icons that
/// `to_library` took off the screen.
fn run(s: &mut Session, library: &mut Vec<Icon>, ops: &[Op]) {
    for op in ops {
        let before = s.layout().clone();
        let ids = all_ids(&before);
        let conts = containers(&before);
        let fs = folders(&before);
        match op {
            Op::Move { item, cont, index } => {
                if let (Some(id), Some(c)) = (pick(&ids, *item), pick(&conts, *cont)) {
                    let _ = s.move_item(
                        &id,
                        Place {
                            container: c,
                            index: *index,
                        },
                    );
                }
            }
            Op::MoveFolder {
                folder,
                cont,
                index,
            } => {
                if let (Some(f), Some(c)) = (pick(&fs, *folder), pick(&conts, *cont)) {
                    let _ = s.move_item(
                        &f.id(),
                        Place {
                            container: c,
                            index: *index,
                        },
                    );
                }
            }
            Op::NewPage { item, index } => {
                if let Some(id) = pick(&ids, *item) {
                    let _ = s.move_to_new_page(&id, *index);
                }
            }
            Op::ToLibrary { item } => {
                if let Some(id) = pick(&ids, *item)
                    && let Ok(icon) = s.to_library(&id)
                {
                    library.push(icon);
                }
            }
            Op::FromLibrary { slot, cont, index } => {
                if let (Some(icon), Some(c)) = (pick(library, *slot), pick(&conts, *cont)) {
                    let to = Place {
                        container: c,
                        index: *index,
                    };
                    if s.from_library(icon.clone(), to).is_ok() {
                        library.retain(|i| i.id() != icon.id());
                    }
                }
            }
            Op::FromLibraryNewPage { slot, index } => {
                if let Some(icon) = pick(library, *slot)
                    && s.from_library_to_new_page(icon.clone(), *index).is_ok()
                {
                    library.retain(|i| i.id() != icon.id());
                }
            }
            Op::CreateFolder { dragged, onto } => {
                if let (Some(a), Some(b)) = (pick(&ids, *dragged), pick(&ids, *onto)) {
                    let _ = s.create_folder(&a, &b, "New");
                }
            }
            Op::Rename { folder, to } => {
                if let Some(f) = pick(&fs, *folder) {
                    let _ = s.rename_folder(f.key(), NAMES[usize::from(*to)]);
                }
            }
            Op::Dissolve { folder } => {
                if let Some(f) = pick(&fs, *folder) {
                    let _ = s.dissolve_folder(f.key());
                }
            }
            Op::Pin { item, cell } => {
                if let Some(id) = pick(&ids, *item) {
                    let _ = s.pin(&id, Cell::new(*cell).unwrap());
                }
            }
            Op::Unpin { item } => {
                if let Some(id) = pick(&ids, *item) {
                    let _ = s.unpin(&id);
                }
            }
        }
    }
}

// ---- comparing layouts -------------------------------------------------------------------

type PageShape = (
    PageKey,
    Vec<Tile>,
    Vec<(ItemId, Cell)>,
    Option<tidy_core::PageLock>,
);

/// A layout as plain data. Pin order is not part of it: the order of the pins of a page has no
/// meaning (spec §6).
fn shape(l: &Layout) -> (Vec<DockTile>, Vec<PageShape>) {
    let pages = l
        .pages()
        .iter()
        .map(|p| {
            let mut pins: Vec<_> = p.pins().iter().cloned().collect();
            pins.sort();
            (p.key(), p.tiles().to_vec(), pins, p.lock().cloned())
        })
        .collect();
    (l.dock().to_vec(), pages)
}

/// A short text of a layout, for failure messages.
fn brief(l: &Layout) -> String {
    let id = |i: &ItemId| match i {
        ItemId::Display(d) => d.as_str().trim_start_matches("com.example.").to_owned(),
        other => format!("{other:?}"),
    };
    let folder = |f: &Folder| {
        let pages: Vec<String> = f
            .pages()
            .iter()
            .map(|p| p.icons().map(|i| id(i.id())).collect::<Vec<_>>().join(" "))
            .collect();
        format!("F{}[{}]", f.key().get(), pages.join(" | "))
    };
    let mut out = String::new();
    let dock: Vec<String> = l
        .dock()
        .iter()
        .map(|t| match t {
            DockTile::Icon(i) => id(i.id()),
            DockTile::Folder(f) => folder(f),
        })
        .collect();
    let _ = writeln!(out, "dock: {}", dock.join(" "));
    for p in l.pages() {
        let tiles: Vec<String> = p
            .tiles()
            .iter()
            .map(|t| match t {
                Tile::Folder(f) => folder(f),
                other => id(&other.id()),
            })
            .collect();
        let mut pins: Vec<String> = p
            .pins()
            .iter()
            .map(|(i, c)| format!("{}@{}", id(i), c.get()))
            .collect();
        pins.sort();
        let _ = writeln!(
            out,
            "page {}{}: {} pins [{}]",
            p.key().get(),
            if p.lock().is_some() { " (locked)" } else { "" },
            tiles.join(" "),
            pins.join(" ")
        );
    }
    out
}

fn lib_of(layouts: &[&Layout]) -> Library {
    let mut lib = Library::new();
    for l in layouts {
        for t in all_tiles(l) {
            lib.insert(t);
        }
    }
    lib
}

fn all_tiles(l: &Layout) -> Vec<Tile> {
    let mut out = Vec::new();
    let folder = |f: &Folder, out: &mut Vec<Tile>| {
        out.extend(f.icons().cloned().map(Tile::Icon));
    };
    for t in l.dock() {
        match t {
            DockTile::Icon(i) => out.push(Tile::Icon(i.clone())),
            DockTile::Folder(f) => folder(f, &mut out),
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            match t {
                Tile::Folder(f) => folder(f, &mut out),
                other => out.push(other.clone()),
            }
        }
    }
    out
}

/// Where each item is: its container, as the dock, a page key, or a folder key (the page of a
/// folder shifts when a page before it empties, so it is not compared).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Where {
    Dock,
    Page(PageKey),
    Folder(FolderKey),
}

fn whereabouts(l: &Layout) -> BTreeMap<ItemId, Where> {
    let mut out = BTreeMap::new();
    let folder = |f: &Folder, out: &mut BTreeMap<ItemId, Where>| {
        out.insert(f.id(), Where::Folder(f.key()));
        for i in f.icons() {
            out.insert(i.id().clone(), Where::Folder(f.key()));
        }
    };
    for t in l.dock() {
        match t {
            DockTile::Icon(i) => {
                out.insert(i.id().clone(), Where::Dock);
            }
            DockTile::Folder(f) => {
                folder(f, &mut out);
                out.insert(f.id(), Where::Dock);
            }
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            match t {
                Tile::Folder(f) => {
                    folder(f, &mut out);
                    out.insert(f.id(), Where::Page(p.key()));
                }
                other => {
                    out.insert(other.id(), Where::Page(p.key()));
                }
            }
        }
    }
    out
}

/// The place of each item: its container and its index there.
fn places(l: &Layout) -> BTreeMap<ItemId, Place> {
    let mut out = BTreeMap::new();
    let at = |container, index: usize| Place {
        container,
        index: u8::try_from(index).unwrap(),
    };
    let folder = |f: &Folder, out: &mut BTreeMap<ItemId, Place>| {
        for (page, p) in f.pages().iter().enumerate() {
            let c = Container::Folder {
                key: f.key(),
                page: u8::try_from(page).unwrap(),
            };
            for (i, icon) in p.icons().enumerate() {
                out.insert(icon.id().clone(), at(c, i));
            }
        }
    };
    for (i, t) in l.dock().iter().enumerate() {
        out.insert(t.id(), at(Container::Dock, i));
        if let DockTile::Folder(f) = t {
            folder(f, &mut out);
        }
    }
    for p in l.pages() {
        for (i, t) in p.tiles().iter().enumerate() {
            out.insert(t.id(), at(Container::Page(p.key()), i));
            if let Tile::Folder(f) = t {
                folder(f, &mut out);
            }
        }
    }
    out
}

/// How many items on screen were read with each display id, under any id.
fn shown(l: &Layout) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    let mut add = |s: Option<&str>| {
        if let Some(s) = s {
            *out.entry(s.to_owned()).or_insert(0) += 1;
        }
    };
    let icon = |i: &Icon| {
        i.raw()
            .get_str("displayIdentifier")
            .or_else(|| i.raw().get_str("bundleIdentifier"))
            .map(str::to_owned)
    };
    for t in l.dock() {
        match t {
            DockTile::Icon(i) => add(icon(i).as_deref()),
            DockTile::Folder(f) => f.icons().for_each(|i| add(icon(i).as_deref())),
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            match t {
                Tile::Icon(i) => add(icon(i).as_deref()),
                Tile::Folder(f) => f.icons().for_each(|i| add(icon(i).as_deref())),
                Tile::Widget(w) => add(Some(w.display().as_str())),
                Tile::Opaque(o) => add(o.raw().get_str("displayIdentifier")),
            }
        }
    }
    out
}

fn where_of(c: Container) -> Where {
    match c {
        Container::Dock => Where::Dock,
        Container::Page(k) => Where::Page(k),
        Container::Folder { key, .. } => Where::Folder(key),
    }
}

fn folder_names(l: &Layout) -> BTreeMap<FolderKey, tidy_core::FolderName> {
    folders(l)
        .iter()
        .map(|f| (f.key(), f.name().clone()))
        .collect()
}

// ---- the properties ----------------------------------------------------------------------

/// 256 cases, or `PROPTEST_CASES`. `PROPTEST_RNG_SEED` picks the seed.
fn config() -> ProptestConfig {
    ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(256),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
            "proptest-regressions",
        ))),
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config())]

    /// Invariant 3.
    #[test]
    fn replay_of_diff_rebuilds_the_target((dock, pages) in arb_state(), ops in arb_ops()) {
        let mut s = state(&dock, &pages);
        let a = s.layout().clone();
        run(&mut s, &mut library_icons(), &ops);
        let b = s.layout().clone();

        prop_assert!(diff(&a, &a).is_empty());
        prop_assert!(diff(&b, &b).is_empty());

        let cs = diff(&a, &b);
        let lib = lib_of(&[&a, &b]);
        let names = Names::for_layouts(&a, &b);
        let text = cs.describe(&names);
        if !cs.is_empty() {
            prop_assert_eq!(text.lines().count(), cs.len());
        }

        let r = replay(&a, &cs, &lib);
        if a.read_only().is_some() {
            prop_assert!(matches!(r, Err(EditError::ReadOnly(_))));
            prop_assert!(cs.is_empty());
            return Ok(());
        }
        let r = r.unwrap();
        prop_assert_eq!(&r.conflicts, &vec![], "{}", text);
        prop_assert_eq!(brief(&r.layout), brief(&b), "{}", text);
        prop_assert_eq!(shape(&r.layout), shape(&b), "{}", text);

        // The order of the list does not matter.
        let mut rev = cs.changes().to_vec();
        rev.reverse();
        let r2 = replay(&a, &ChangeSet::from_changes(rev).unwrap(), &lib).unwrap();
        prop_assert_eq!(&r2.conflicts, &vec![]);
        prop_assert_eq!(brief(&r2.layout), brief(&b), "reversed: {}", text);
        prop_assert_eq!(shape(&r2.layout), shape(&b));

        // On the target, every change is in effect already.
        let again = replay(&b, &cs, &lib).unwrap();
        prop_assert_eq!(&again.conflicts, &vec![], "{}", text);
        prop_assert_eq!(brief(&again.layout), brief(&b), "on target: {}", text);
        prop_assert_eq!(shape(&again.layout), shape(&b), "{}", text);
    }

    /// The different-base case: `c` is `a` plus other edits.
    #[test]
    fn replay_on_another_base_applies_what_applies(
        (dock, pages) in arb_state_with(true),
        ours in arb_ops(),
        theirs in arb_ops(),
    ) {
        let mut s = state(&dock, &pages);
        let a = s.layout().clone();
        let mut library = library_icons();
        run(&mut s, &mut library, &ours);
        let b = s.layout().clone();
        // Back to `a`, then the other edits. Keys are never made twice in one session.
        while s.undo() {}
        prop_assert_eq!(s.layout(), &a);
        let mut library_c = library_icons();
        run(&mut s, &mut library_c, &theirs);
        let c = s.layout().clone();

        let cs = diff(&a, &b);
        let mut lib = lib_of(&[&a, &b, &c]);
        for i in library_icons() {
            lib.insert_icon(i);
        }
        let r = replay(&c, &cs, &lib);
        if c.read_only().is_some() {
            prop_assert!(matches!(r, Err(EditError::ReadOnly(_))));
            return Ok(());
        }
        let r = r.unwrap();
        let again = replay(&c, &cs, &lib).unwrap();
        prop_assert_eq!(&r, &again, "replay is deterministic");
        check_changed_base(&c, &cs, &lib, &r)?;
        check_postconditions(&a, &b, &c, &cs, &lib, &r)?;
    }

    /// The different-base case after a re-read: `c` is what the phone sends, with edits made on
    /// the phone, and the draft's edits are replayed onto it.
    #[test]
    fn reread_keeping_edits_applies_what_applies(
        (dock, pages) in arb_state_with(true),
        ours in arb_ops(),
        theirs in arb_phone_edits(),
        removals in prop::collection::vec(0usize..200, 0..3),
    ) {
        let (mut s, a_value) = (state(&dock, &pages), value(&dock, &pages));
        let a = s.layout().clone();
        let mut library = library_icons();
        run(&mut s, &mut library, &ours);
        let b = s.layout().clone();
        let cs = diff(&a, &b);
        let mut lib = lib_of(&[&a, &b]);
        for i in library_icons() {
            lib.insert_icon(i);
        }

        let (_, conflicts) = s
            .reread_keeping_edits(&phone(&a_value, &theirs), Arc::new(Grid::default()), &lib)
            .unwrap();
        let c = s.base().clone();
        let r = match replay(&c, &cs, &lib) {
            Ok(r) => r,
            Err(e) => {
                prop_assert!(matches!(e, EditError::ReadOnly(_)));
                prop_assert_eq!(s.layout(), &c);
                prop_assert_eq!(conflicts.len(), cs.len());
                return Ok(());
            }
        };
        prop_assert_eq!(&conflicts, &r.conflicts);
        prop_assert_eq!(s.layout(), &r.layout);
        check_changed_base(&c, &cs, &lib, &r)?;
        check_postconditions(&a, &b, &c, &cs, &lib, &r)?;

        // A draft that also removes widgets and other items that are not apps. No edit op
        // removes one, so replay makes that draft from `b`.
        let b2 = remove_tiles(&b, &removals);
        let cs2 = diff(&a, &b2);
        let r2 = replay(&c, &cs2, &lib).unwrap();
        check_changed_base(&c, &cs2, &lib, &r2)?;
        check_postconditions(&a, &b2, &c, &cs2, &lib, &r2)?;
    }
}

/// The checks of a replay on a base `c` that is not the layout the list came from.
#[allow(clippy::too_many_lines)] // one check per paragraph
fn check_changed_base(
    c: &Layout,
    cs: &ChangeSet,
    lib: &Library,
    r: &Replayed,
) -> Result<(), TestCaseError> {
    let text = format!(
        "{}\nbase:\n{}result:\n{}conflicts: {:?}",
        cs.describe(&Names::for_layouts(c, &r.layout)),
        brief(c),
        brief(&r.layout),
        r.conflicts
    );
    let labels = Names::for_layouts(c, &r.layout);

    // Conflicts are changes of the list, once each, in the order of the list.
    let mut at = 0;
    for conflict in &r.conflicts {
        let found = cs.changes()[at..]
            .iter()
            .position(|ch| *ch == conflict.change);
        prop_assert!(
            found.is_some(),
            "{:?} is not a change of the list",
            conflict
        );
        at += found.unwrap() + 1;
        prop_assert!(!conflict.describe(&labels).contains('\n'));
    }
    let conflicted = |ch: &Change| r.conflicts.iter().any(|x| x.change == *ch);

    // Locked pages are never touched.
    for p in c.pages() {
        if p.lock().is_some() {
            prop_assert!(
                r.layout.pages().iter().any(|q| Arc::ptr_eq(q, p)),
                "locked page {:?} changed\n{}",
                p.key(),
                text
            );
        }
    }

    let before = whereabouts(c);
    let after = whereabouts(&r.layout);

    // Items no change names stay in their container (a folder page may shift).
    let named: BTreeSet<&ItemId> = cs
        .iter()
        .filter_map(|ch| match ch {
            Change::Moved { item, .. }
            | Change::Reordered { item, .. }
            | Change::ToLibrary { item, .. }
            | Change::FromLibrary { item, .. }
            | Change::Removed { item, .. }
            | Change::Added { item, .. } => Some(item),
            _ => None,
        })
        .collect();
    for (id, w) in &before {
        if named.contains(id) {
            continue;
        }
        let moved_with_folder = matches!(id, ItemId::Folder(_));
        if !moved_with_folder {
            prop_assert_eq!(
                after.get(id),
                Some(w),
                "{:?} moved without a change\n{}",
                id,
                text
            );
        }
    }

    // An applied change has its effect.
    for ch in cs.iter().filter(|ch| !conflicted(ch)) {
        match ch {
            Change::Moved { item, to, .. }
            | Change::FromLibrary { item, to }
            | Change::Added { item, to, .. } => {
                // A move into a folder page may land on another page when pages emptied.
                prop_assert_eq!(
                    after.get(item),
                    Some(&where_of(to.container)),
                    "{:?}\n{}",
                    ch,
                    text
                );
            }
            Change::Reordered { item, within, .. } => {
                prop_assert_eq!(
                    after.get(item),
                    Some(&where_of(*within)),
                    "{:?}\n{}",
                    ch,
                    text
                );
            }
            Change::ToLibrary { item, .. } | Change::Removed { item, .. } => {
                prop_assert!(!after.contains_key(item), "{:?}\n{}", ch, text);
            }
            Change::FolderRenamed { key, to, .. } => {
                if let Some(n) = folder_names(&r.layout).get(key) {
                    prop_assert_eq!(n, to);
                }
            }
            Change::Pinned { item, page, cell } => {
                let p = r.layout.pages().iter().find(|p| p.key() == *page);
                prop_assert_eq!(
                    p.and_then(|p| p.pins().get(item)),
                    Some(*cell),
                    "{:?}\n{}",
                    ch,
                    text
                );
            }
            Change::Unpinned { item, .. } => {
                for p in r.layout.pages() {
                    prop_assert!(p.pins().get(item).is_none(), "{:?}\n{}", ch, text);
                }
            }
            _ => {}
        }
    }

    // Nothing comes from nowhere: every item is in `c` or in the library.
    for id in after.keys() {
        prop_assert!(
            before.contains_key(id) || matches!(id, ItemId::Folder(_)) || lib.get(id).is_some(),
            "{:?} appeared",
            id
        );
    }
    // A conflict has a reason that is not a limit unless the layout was nearly full.
    for conflict in &r.conflicts {
        if let ConflictReason::BreaksLimit(_) = conflict.reason {
            prop_assert!(cs.iter().any(|ch| *ch == conflict.change));
        }
    }
    // A conflict has a reason that is not a limit unless the layout was nearly full.
    for conflict in &r.conflicts {
        if let ConflictReason::BreaksLimit(_) = conflict.reason {
            prop_assert!(cs.iter().any(|ch| *ch == conflict.change));
        }
    }

    // An applied change puts its item no later than its slot, on the folder page it names.
    let now = places(&r.layout);
    for ch in cs.iter().filter(|ch| !conflicted(ch)) {
        let (item, to) = match ch {
            Change::Moved { item, to, .. }
            | Change::FromLibrary { item, to }
            | Change::Added { item, to, .. } => (item, *to),
            Change::Reordered {
                item, within, to, ..
            } => (
                item,
                Place {
                    container: *within,
                    index: *to,
                },
            ),
            _ => continue,
        };
        let got = now.get(item).copied();
        prop_assert!(got.is_some(), "{:?} is gone\n{}", ch, text);
        let got = got.unwrap();
        if matches!(to.container, Container::Folder { .. }) {
            prop_assert_eq!(got.container, to.container, "{:?}\n{}", ch, text);
        }
        prop_assert!(got.index <= to.index, "{:?} is at {:?}\n{}", ch, got, text);
    }

    // Replay never puts an app on screen that is there already.
    let (was, is) = (shown(c), shown(&r.layout));
    for (id, n) in &is {
        let allowed = was.get(id).copied().unwrap_or(1);
        prop_assert!(
            *n <= allowed,
            "{} is on screen {} times, was {:?}\n{}",
            id,
            n,
            was.get(id),
            text
        );
    }

    // A change dropped for a full dock or folder page does not fit with the changes that
    // applied: the limit is the reason, not the order of the retries.
    for conflict in &r.conflicts {
        if let ConflictReason::BreaksLimit(
            LayoutError::DockOverCapacity { .. } | LayoutError::FolderPageOverCapacity { .. },
        ) = conflict.reason
        {
            let with = cs.select(|ch| !conflicted(ch) || *ch == conflict.change);
            let again = replay(c, &with, lib).unwrap();
            prop_assert!(!again.conflicts.is_empty(), "{:?} fits\n{}", conflict, text);
        }
    }
    Ok(())
}

/// `l` without the tiles that `picks` choose among the widgets, stacks, web clips and other
/// items that are not apps or folders on its unlocked pages.
fn remove_tiles(l: &Layout, picks: &[usize]) -> Layout {
    let mut out = l.clone();
    for n in picks {
        let found: Vec<Change> = out
            .pages()
            .iter()
            .filter(|p| p.lock().is_none())
            .flat_map(|p| {
                p.tiles().iter().enumerate().filter_map(move |(i, t)| {
                    let kind = ItemKind::of(t);
                    (!matches!(kind, ItemKind::App | ItemKind::Folder)).then(|| Change::Removed {
                        item: t.id(),
                        kind,
                        from: Place {
                            container: Container::Page(p.key()),
                            index: u8::try_from(i).unwrap(),
                        },
                    })
                })
            })
            .collect();
        let Some(change) = pick(&found, *n) else {
            break;
        };
        let cs = ChangeSet::from_changes(vec![change]).unwrap();
        if let Ok(r) = replay(&out, &cs, &Library::new())
            && r.conflicts.is_empty()
        {
            out = r.layout;
        }
    }
    out
}

/// What each item is, by id: the kind of each tile and folder icon.
fn kinds(l: &Layout) -> BTreeMap<ItemId, ItemKind> {
    let mut out = BTreeMap::new();
    let folder = |f: &Folder, out: &mut BTreeMap<ItemId, ItemKind>| {
        out.insert(f.id(), ItemKind::Folder);
        for i in f.icons() {
            out.insert(i.id().clone(), ItemKind::of_icon(i));
        }
    };
    for t in l.dock() {
        match t {
            DockTile::Icon(i) => {
                out.insert(i.id().clone(), ItemKind::of_icon(i));
            }
            DockTile::Folder(f) => folder(f, &mut out),
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            match t {
                Tile::Folder(f) => folder(f, &mut out),
                other => {
                    out.insert(other.id(), ItemKind::of(other));
                }
            }
        }
    }
    out
}

/// The display id each item was read with, by id.
fn shown_ids(tiles: &[Tile]) -> BTreeMap<ItemId, String> {
    tiles
        .iter()
        .filter_map(|t| {
            let raw = match t {
                Tile::Icon(i) => i.raw(),
                Tile::Widget(w) => w.raw(),
                Tile::Opaque(o) => o.raw(),
                Tile::Folder(_) => return None,
            };
            let s = raw
                .get_str("displayIdentifier")
                .or_else(|| raw.get_str("bundleIdentifier"))?;
            Some((t.id(), s.to_owned()))
        })
        .collect()
}

fn folder_pages(l: &Layout) -> BTreeMap<FolderKey, Vec<Vec<ItemId>>> {
    folders(l)
        .iter()
        .map(|f| {
            let pages = f
                .pages()
                .iter()
                .map(|p| p.icons().map(|i| i.id().clone()).collect())
                .collect();
            (f.key(), pages)
        })
        .collect()
}

/// The page keys before and after `key` among the pages both orders have.
fn neighbours(
    order: &[PageKey],
    other: &[PageKey],
    key: PageKey,
) -> (Option<PageKey>, Option<PageKey>) {
    let common: Vec<PageKey> = order
        .iter()
        .copied()
        .filter(|k| other.contains(k))
        .collect();
    let at = common.iter().position(|k| *k == key).unwrap();
    (
        at.checked_sub(1).map(|i| common[i]),
        common.get(at + 1).copied(),
    )
}

/// Every change that replay applied holds on its result, checked against the draft `b` (the
/// list is `diff(a, b)`, replayed on `c`): the item of the kind `b` has is where `b` has it, at
/// a slot no later, beside the icons `b` has beside it in a folder, and nothing else on screen
/// shows as it; a removed item is gone with every copy; folders, pins and new pages are as in
/// `b`. A change that does not hold must be a conflict.
#[allow(clippy::too_many_lines)] // one check per change
fn check_postconditions(
    a: &Layout,
    b: &Layout,
    c: &Layout,
    cs: &ChangeSet,
    lib: &Library,
    replayed: &Replayed,
) -> Result<(), TestCaseError> {
    let result = &replayed.layout;
    let text = format!(
        "{}\nbase:\n{}draft:\n{}result:\n{}conflicts: {:?}",
        cs.describe(&Names::for_layouts(c, result)),
        brief(c),
        brief(b),
        brief(result),
        replayed.conflicts
    );
    let conflicted = |ch: &Change| replayed.conflicts.iter().any(|x| x.change == *ch);
    let (want, now) = (places(b), places(result));
    let (want_kind, now_kind, base_kind, old_kind) = (kinds(b), kinds(result), kinds(c), kinds(a));
    let mut tiles = all_tiles(a);
    tiles.extend(all_tiles(b));
    tiles.extend(all_tiles(c));
    tiles.extend(
        cs.iter()
            .filter_map(|ch| match ch {
                Change::FromLibrary { item, .. } | Change::Added { item, .. } => lib.get(item),
                _ => None,
            })
            .cloned(),
    );
    let shown_as = shown_ids(&tiles);
    let on_screen = shown(result);
    let (want_folders, now_folders) = (folder_pages(b), folder_pages(result));
    // Items whose change did not apply are where `c` has them: they say nothing of a folder page.
    let stuck: BTreeSet<&ItemId> = cs
        .iter()
        .filter(|ch| conflicted(ch))
        .filter_map(|ch| match ch {
            Change::Moved { item, .. }
            | Change::Reordered { item, .. }
            | Change::ToLibrary { item, .. }
            | Change::FromLibrary { item, .. }
            | Change::Removed { item, .. }
            | Change::Added { item, .. } => Some(item),
            _ => None,
        })
        .collect();
    let page_of = |pages: &[Vec<ItemId>], id: &ItemId| pages.iter().position(|p| p.contains(id));

    for ch in cs.iter().filter(|ch| !conflicted(ch)) {
        match ch {
            Change::Moved { item, .. }
            | Change::Reordered { item, .. }
            | Change::FromLibrary { item, .. }
            | Change::Added { item, .. } => {
                let w = want[item];
                let got = now.get(item).copied();
                prop_assert!(got.is_some(), "{:?} is gone\n{}", ch, text);
                let got = got.unwrap();
                prop_assert_eq!(got.container, w.container, "{:?}\n{}", ch, text);
                prop_assert!(got.index <= w.index, "{:?} at {:?}\n{}", ch, got, text);
                prop_assert_eq!(
                    now_kind.get(item),
                    want_kind.get(item),
                    "{:?}\n{}",
                    ch,
                    text
                );
                if let Some(id) = shown_as.get(item) {
                    prop_assert_eq!(on_screen.get(id), Some(&1), "{:?} copies\n{}", ch, text);
                }
                if let Container::Folder { key, page } = w.container {
                    let (tp, rp) = (&want_folders[&key], &now_folders[&key]);
                    let page = usize::from(page);
                    for (p, ids) in rp.iter().enumerate() {
                        for y in ids {
                            if y == item || stuck.contains(y) {
                                continue;
                            }
                            if let Some(t) = page_of(tp, y) {
                                prop_assert_eq!(
                                    t == page,
                                    p == page,
                                    "{:?}: {:?} is on another page than in the draft\n{}",
                                    ch,
                                    y,
                                    text
                                );
                            }
                        }
                    }
                }
            }
            Change::ToLibrary { item, .. } | Change::Removed { item, .. } => {
                prop_assert!(!now.contains_key(item), "{:?}\n{}", ch, text);
                // What left is what the draft took: an item of the kind `a` had.
                if let Some(k) = base_kind.get(item) {
                    prop_assert_eq!(Some(k), old_kind.get(item), "{:?}\n{}", ch, text);
                }
                if let Some(id) = shown_as.get(item) {
                    prop_assert_eq!(on_screen.get(id), None, "{:?} copies\n{}", ch, text);
                }
            }
            Change::FolderCreated { key, .. } => {
                let (w, got) = (want[&ItemId::Folder(*key)], now.get(&ItemId::Folder(*key)));
                prop_assert!(got.is_some(), "{:?}\n{}", ch, text);
                prop_assert_eq!(got.unwrap().container, w.container, "{:?}\n{}", ch, text);
                prop_assert!(got.unwrap().index <= w.index, "{:?}\n{}", ch, text);
            }
            Change::FolderRenamed { key, .. } => {
                prop_assert_eq!(
                    folder_names(result).get(key).cloned(),
                    folder_names(b).get(key).cloned(),
                    "{:?}\n{}",
                    ch,
                    text
                );
            }
            Change::FolderDissolved { key, .. } => {
                prop_assert!(
                    !now.contains_key(&ItemId::Folder(*key)),
                    "{:?}\n{}",
                    ch,
                    text
                );
            }
            Change::Pinned { item, page, cell } => {
                let p = result.pages().iter().find(|p| p.key() == *page);
                prop_assert_eq!(
                    p.and_then(|p| p.pins().get(item)),
                    Some(*cell),
                    "{:?}\n{}",
                    ch,
                    text
                );
            }
            Change::Unpinned { item, page, .. } => {
                let p = result.pages().iter().find(|p| p.key() == *page);
                prop_assert!(
                    p.and_then(|p| p.pins().get(item)).is_none(),
                    "{:?}\n{}",
                    ch,
                    text
                );
            }
            Change::PageAdded { key, .. } => {
                let order = |l: &Layout| l.pages().iter().map(|p| p.key()).collect::<Vec<_>>();
                let (w, got) = (order(b), order(result));
                if got.contains(key) {
                    prop_assert_eq!(
                        neighbours(&got, &w, *key),
                        neighbours(&w, &got, *key),
                        "{:?}\n{}",
                        ch,
                        text
                    );
                }
            }
            Change::PageCount { .. } => {}
        }
    }
    Ok(())
}
