//! `diff` and `replay`, as properties over random layouts (O§13 invariant 3, PR 9 review).
//!
//! `diff`: `diff(a, a)` is empty, every change names a place the item has in the layout it
//! names, every item that changed container is named by a change, and every item that kept its
//! id and changed content is named by `Change::Edited`.
//!
//! `replay`: `base` is a random state, `draft` is `base` with random user edits, and `fresh` is
//! `base` with random phone edits. The phone edits come two ways: edit ops on the same session,
//! and edits of the reply plist read back with `Session::reread_keeping_edits` (installs,
//! deletions, moves, copies, folders dissolved and made again under the same name, an app
//! replaced by a web clip with its display id, web clips without a display id, renames, pages
//! added and removed, a folder's icons replaced under the same key, a page locked by an item tidy
//! does not model, the page of a folder locked, an item given another field, a folder given a
//! field or another key order, two pages swapped, and `iconModDate` rewritten in an item or in
//! the dictionaries nested in it, an entry decode does not model put in the dock or in a folder,
//! and such entries rewritten where they are). The user edits include an app put back
//! with its id and other data, a folder moved on its page, and an item put next to a folder.
//! Pins come only from the draft: a read never holds pins (P18). A third property makes the
//! draft a read too, with the phone edits as the user's, so a draft can hold what no edit op
//! makes; there the phone often makes the user's edits again. Replay must refuse exactly when
//! one of the three layouts is view-only.
//!
//! The oracle works from the three layouts alone, never from the replay code or the fields of a
//! change. It splits each layout into parts (the page list, the dock, each page, each folder) and
//! calls a part user-changed when `draft` differs from `base` there, phone-changed when `fresh`
//! does. The dock and a page hold their folders whole: name, dictionary, key order and pages. Replay either reports conflicts, or returns a layout whose every part is the draft's
//! version when only the user changed it and the fresh version otherwise. With conflicts, a part
//! is still one of those two versions. Every part both sides changed, and every user-changed
//! part the result does not have as the draft has it, is named by a conflict, and so is every
//! change that touches such a part. A change inside a folder touches the folder's dock or page. A folder
//! the user moved is where the draft has it only if the phone did not change it. Every page
//! locked in `fresh` is in the result as `fresh` has it. Unless the result is `fresh` itself (no
//! edit kept), its item identities are those of `fresh` plus what the user added and minus what
//! the user removed, and no identity shows twice unless it does in `fresh`.
//!
//! Liveness: with `fresh == base` replay returns the draft, and with `draft == base` it returns
//! `fresh`, both without a conflict. A session re-read of the same reply bytes keeps the draft,
//! and so does a re-read where the phone only rewrote `iconModDate`, at any depth.
//!
//! States are synthetic (`tests/common/synth.rs`) and go through `decode`, so locked pages and
//! view-only layouts come up. Ids are fictional. The RNG seed is fixed; set `PROPTEST_RNG_SEED`
//! to explore other cases.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use bytes::Bytes;
use plist::Value;
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed, TestCaseError};
use tidy_core::{
    Cell, Change, Container, DockTile, Folder, FolderKey, FolderName, Grid, Icon, ItemId, ItemKind,
    Layout, Lost, Names, PageKey, PageLock, Place, RawDict, RawReply, ReplayRefused, Replayed,
    Session, Tile, diff, replay,
};

use common::dates::portable_date;
use common::synth::{Shape, state, value};
use common::{all_ids, display, folders, read_layout};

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
                3 => Shape::Nested,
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
                // An entry no dock type holds: the layout is view-only.
                1 => Just(Shape::Nested),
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
    /// An app goes to the App Library, and an icon with its id and other data comes back to the
    /// same place.
    Reinsert {
        item: usize,
    },
    /// A folder moves inside the dock or the page that holds it.
    NudgeFolder {
        folder: usize,
        index: u8,
    },
    /// An item goes next to a folder, before or after it.
    BesideFolder {
        item: usize,
        folder: usize,
        after: bool,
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
        1 => n.clone().prop_map(|item| Op::Unpin { item }),
        2 => n.clone().prop_map(|item| Op::Reinsert { item }),
        2 => (n.clone(), arb_index()).prop_map(|(folder, index)| Op::NudgeFolder { folder, index }),
        2 => (n.clone(), n, any::<bool>()).prop_map(|(item, folder, after)| Op::BesideFolder { item, folder, after }),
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
    /// An item goes to another list.
    Move {
        item: usize,
        cont: usize,
        index: usize,
    },
    /// An app is replaced by a web clip with its display id.
    AppToClip {
        item: usize,
    },
    /// A web clip without a display id: the read gives it an anonymous id.
    AnonClip {
        cont: usize,
        index: usize,
    },
    /// A folder is dissolved and a folder of the same name made of its first icon and a new app:
    /// the re-read may give it the old folder's key.
    RecreateFolder {
        folder: usize,
    },
    AddPage {
        index: usize,
    },
    /// A page goes, with its items.
    RemovePage {
        page: usize,
    },
    /// A folder keeps its place and name, and its icons become its first icon and a new app:
    /// the re-read may give it the old folder's key.
    RefillFolder {
        folder: usize,
    },
    /// An item tidy does not model, with no size, goes on a page: the page locks.
    Lock {
        page: usize,
        index: usize,
    },
    /// An item keeps its id and gets another field.
    Flag {
        item: usize,
    },
    /// The page that holds a folder locks.
    LockFolderPage {
        folder: usize,
        index: usize,
    },
    /// A folder's dictionary gets a field tidy keeps and does not show.
    FolderField {
        folder: usize,
    },
    /// A folder's dictionary keys come in the reverse order.
    FolderKeyOrder {
        folder: usize,
    },
    /// Two pages next to each other change places.
    SwapPages {
        page: usize,
    },
    /// Every dictionary in the lists a page holds (entries decode keeps no tile for) comes in
    /// the reverse key order.
    NestedKeyOrder {
        page: usize,
    },
    /// A list holding `{stable: "user value <value>"}` goes into the dock: decode keeps the
    /// dock's raw entries and the layout is view-only.
    UnmodeledInDock {
        index: usize,
        value: u8,
    },
    /// The same list goes into a page of a folder, in the dock or on a page: the folder's page
    /// locks, or the layout is view-only.
    UnmodeledInFolder {
        list: usize,
        index: usize,
        value: u8,
    },
    /// Every `stable` value in the reply becomes `user value <value>`: unmodeled entries change
    /// where they are.
    RewriteUnmodeled {
        value: u8,
    },
    /// The phone rewrites `iconModDate` of an item: in its own dictionary, or in every
    /// dictionary nested in it (a stack's elements, say). Not a change for `diff` or `replay`.
    ModDate {
        item: usize,
        nested: bool,
        tick: u64,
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
        2 => (n.clone(), 0usize..3).prop_map(|(folder, to)| PhoneEdit::RenameFolder { folder, to }),
        2 => (1usize..3).prop_map(|count| PhoneEdit::FillDock { count }),
        3 => (n.clone(), n.clone(), 0usize..12).prop_map(|(item, cont, index)| PhoneEdit::Move { item, cont, index }),
        2 => n.clone().prop_map(|item| PhoneEdit::AppToClip { item }),
        2 => (n.clone(), 0usize..12).prop_map(|(cont, index)| PhoneEdit::AnonClip { cont, index }),
        2 => n.clone().prop_map(|folder| PhoneEdit::RecreateFolder { folder }),
        1 => (1usize..8).prop_map(|index| PhoneEdit::AddPage { index }),
        1 => n.clone().prop_map(|page| PhoneEdit::RemovePage { page }),
        2 => n.clone().prop_map(|folder| PhoneEdit::RefillFolder { folder }),
        1 => (n.clone(), 0usize..12).prop_map(|(page, index)| PhoneEdit::Lock { page, index }),
        2 => n.clone().prop_map(|item| PhoneEdit::Flag { item }),
        1 => (n.clone(), 0usize..12).prop_map(|(folder, index)| PhoneEdit::LockFolderPage { folder, index }),
        1 => n.clone().prop_map(|folder| PhoneEdit::FolderField { folder }),
        1 => n.clone().prop_map(|folder| PhoneEdit::FolderKeyOrder { folder }),
        1 => n.clone().prop_map(|page| PhoneEdit::SwapPages { page }),
        1 => n.clone().prop_map(|page| PhoneEdit::NestedKeyOrder { page }),
        2 => arb_mod_date(),
        1 => (0usize..6, 0u8..2).prop_map(|(index, value)| PhoneEdit::UnmodeledInDock { index, value }),
        1 => (n.clone(), 0usize..12, 0u8..2).prop_map(|(list, index, value)| PhoneEdit::UnmodeledInFolder { list, index, value }),
        1 => (0u8..2).prop_map(|value| PhoneEdit::RewriteUnmodeled { value }),
    ]
}

fn arb_mod_date() -> impl Strategy<Value = PhoneEdit> {
    (0usize..200, any::<bool>(), 0u64..128).prop_map(|(item, nested, tick)| PhoneEdit::ModDate {
        item,
        nested,
        tick,
    })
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

fn clip_dict(id: Option<&str>) -> Value {
    let mut d = plist::Dictionary::new();
    if let Some(id) = id {
        d.insert("displayIdentifier".to_owned(), Value::String(id.to_owned()));
    }
    d.insert(
        "webClipURL".to_owned(),
        Value::String("https://example.invalid/".to_owned()),
    );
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
        .to_writer_binary(&mut bytes)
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

/// `icon` with one more field, as a read of a phone that shows it so gives it. `None` when the
/// read does not give one icon with the same id.
fn flagged(icon: &Icon) -> Option<Icon> {
    let mut d = icon.raw().as_dictionary().clone();
    d.insert("hidden".to_owned(), Value::Boolean(true));
    let mut bytes = Vec::new();
    Value::Array(vec![
        Value::Array(vec![]),
        Value::Array(vec![Value::Dictionary(d)]),
    ])
    .to_writer_binary(&mut bytes)
    .ok()?;
    let (l, _) = read_layout(&RawReply::parse(Bytes::from(bytes)).ok()?).ok()?;
    match l.pages().first()?.tiles() {
        [Tile::Icon(i)] if i.id() == icon.id() => Some(i.clone()),
        _ => None,
    }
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
#[allow(clippy::too_many_lines)] // one arm per edit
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
            PhoneEdit::Move { item, cont, index } => {
                if let Some((path, i)) = pick(&all, *item) {
                    let it = list_mut(&mut v, path).unwrap().remove(i);
                    let folder = it
                        .as_dictionary()
                        .is_some_and(|d| d.contains_key("iconLists"));
                    let to: Vec<ListPath> = list_paths(&v)
                        .into_iter()
                        .filter(|p| !folder || p.1.is_none())
                        .collect();
                    let to = pick(&to, *cont).unwrap_or(path);
                    if let Some(l) = list_mut(&mut v, to) {
                        l.insert((*index).min(l.len()), it);
                    }
                }
            }
            PhoneEdit::AppToClip { item } => {
                let apps = matching(&v, all, |d| {
                    d.contains_key("bundleIdentifier") && !d.contains_key("iconLists")
                });
                if let Some((path, i)) = pick(&apps, *item) {
                    let l = list_mut(&mut v, path).unwrap();
                    let id = l[i]
                        .as_dictionary()
                        .and_then(|d| d.get("displayIdentifier"))
                        .and_then(Value::as_string)
                        .unwrap_or("com.example.clip")
                        .to_owned();
                    l[i] = clip_dict(Some(&id));
                }
            }
            PhoneEdit::AnonClip { cont, index } => {
                if let Some(to) = pick(&paths, *cont) {
                    let l = list_mut(&mut v, to).unwrap();
                    l.insert((*index).min(l.len()), clip_dict(None));
                }
            }
            PhoneEdit::RecreateFolder { folder } => {
                let fs = matching(&v, all, |d| d.contains_key("iconLists"));
                if let Some((path, i)) = pick(&fs, *folder) {
                    fresh += 1;
                    let new = app_dict(&format!("com.example.new{fresh}"));
                    let l = list_mut(&mut v, path).unwrap();
                    let d = l[i].as_dictionary_mut().unwrap();
                    let mut icons: Vec<Value> = d
                        .get("iconLists")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_array)
                        .flatten()
                        .cloned()
                        .collect();
                    let first = if icons.is_empty() {
                        vec![]
                    } else {
                        vec![icons.remove(0)]
                    };
                    let page: Vec<Value> = first.into_iter().chain([new]).collect();
                    d.insert(
                        "iconLists".to_owned(),
                        Value::Array(vec![Value::Array(page)]),
                    );
                    for (k, icon) in icons.into_iter().enumerate() {
                        l.insert(i + 1 + k, icon);
                    }
                }
            }
            PhoneEdit::AddPage { index } => {
                fresh += 1;
                let top = v.as_array_mut().unwrap();
                let page = Value::Array(vec![app_dict(&format!("com.example.new{fresh}"))]);
                top.insert((*index).min(top.len()).max(1), page);
            }
            PhoneEdit::RemovePage { page } => {
                let top = v.as_array_mut().unwrap();
                if top.len() > 1 {
                    let at = 1 + page % (top.len() - 1);
                    top.remove(at);
                }
            }
            PhoneEdit::RefillFolder { folder } => {
                let fs = matching(&v, all, |d| d.contains_key("iconLists"));
                if let Some((path, i)) = pick(&fs, *folder) {
                    fresh += 1;
                    let new = app_dict(&format!("com.example.new{fresh}"));
                    let d = list_mut(&mut v, path).unwrap()[i]
                        .as_dictionary_mut()
                        .unwrap();
                    let first = d
                        .get("iconLists")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_array)
                        .flatten()
                        .next()
                        .cloned();
                    let page: Vec<Value> = first.into_iter().chain([new]).collect();
                    d.insert(
                        "iconLists".to_owned(),
                        Value::Array(vec![Value::Array(page)]),
                    );
                }
            }
            PhoneEdit::Lock { page, index } => {
                let top = v.as_array_mut().unwrap();
                if top.len() > 1 {
                    fresh += 1;
                    let mut d = plist::Dictionary::new();
                    d.insert(
                        "elementType".to_owned(),
                        Value::String("appPredictions".to_owned()),
                    );
                    d.insert(
                        "displayIdentifier".to_owned(),
                        Value::String(format!("com.example.lock{fresh}")),
                    );
                    let at = 1 + page % (top.len() - 1);
                    let l = top[at].as_array_mut().unwrap();
                    l.insert((*index).min(l.len()), Value::Dictionary(d));
                }
            }
            PhoneEdit::LockFolderPage { folder, index } => {
                let on_pages: Vec<(ListPath, usize)> =
                    matching(&v, all, |d| d.contains_key("iconLists"))
                        .into_iter()
                        .filter(|((t, inner), _)| *t > 0 && inner.is_none())
                        .collect();
                if let Some((path, _)) = pick(&on_pages, *folder) {
                    fresh += 1;
                    let mut d = plist::Dictionary::new();
                    d.insert(
                        "elementType".to_owned(),
                        Value::String("appPredictions".to_owned()),
                    );
                    d.insert(
                        "displayIdentifier".to_owned(),
                        Value::String(format!("com.example.lock{fresh}")),
                    );
                    let l = list_mut(&mut v, path).unwrap();
                    l.insert((*index).min(l.len()), Value::Dictionary(d));
                }
            }
            PhoneEdit::FolderField { folder } => {
                let fs = matching(&v, all, |d| d.contains_key("iconLists"));
                if let Some((path, i)) = pick(&fs, *folder) {
                    let d = list_mut(&mut v, path).unwrap()[i]
                        .as_dictionary_mut()
                        .unwrap();
                    d.insert("tidyExtra".to_owned(), Value::Boolean(true));
                }
            }
            PhoneEdit::FolderKeyOrder { folder } => {
                let fs = matching(&v, all, |d| d.contains_key("iconLists"));
                if let Some((path, i)) = pick(&fs, *folder) {
                    let d = list_mut(&mut v, path).unwrap()[i]
                        .as_dictionary_mut()
                        .unwrap();
                    let mut keys: Vec<(String, Value)> =
                        d.iter().map(|(k, x)| (k.clone(), x.clone())).collect();
                    keys.reverse();
                    *d = keys.into_iter().collect();
                }
            }
            PhoneEdit::SwapPages { page } => {
                let top = v.as_array_mut().unwrap();
                if top.len() > 2 {
                    let at = 1 + page % (top.len() - 2);
                    top.swap(at, at + 1);
                }
            }
            PhoneEdit::NestedKeyOrder { page } => {
                let top = v.as_array_mut().unwrap();
                if top.len() > 1 {
                    let at = 1 + page % (top.len() - 1);
                    for entry in top[at].as_array_mut().unwrap() {
                        if let Value::Array(_) = entry {
                            reverse_keys(entry);
                        }
                    }
                }
            }
            PhoneEdit::ModDate { item, nested, tick } => {
                if let Some((path, i)) = pick(&all, *item)
                    && let Some(d) = list_mut(&mut v, path).unwrap()[i].as_dictionary_mut()
                {
                    let date = portable_date(1_700_000_000, *tick);
                    if *nested {
                        stamp_nested(d, &date);
                    } else {
                        d.insert("iconModDate".to_owned(), date);
                    }
                }
            }
            PhoneEdit::UnmodeledInDock { index, value } => {
                let l = list_mut(&mut v, (0, None)).unwrap();
                l.insert((*index).min(l.len()), unmodeled(*value));
            }
            PhoneEdit::UnmodeledInFolder { list, index, value } => {
                let inner: Vec<ListPath> = paths.into_iter().filter(|p| p.1.is_some()).collect();
                if let Some(path) = pick(&inner, *list) {
                    let l = list_mut(&mut v, path).unwrap();
                    l.insert((*index).min(l.len()), unmodeled(*value));
                }
            }
            PhoneEdit::RewriteUnmodeled { value } => rewrite_stable(&mut v, *value),
            PhoneEdit::Flag { item } => {
                let plain = matching(&v, all, |d| !d.contains_key("iconLists"));
                if let Some((path, i)) = pick(&plain, *item) {
                    let d = list_mut(&mut v, path).unwrap()[i]
                        .as_dictionary_mut()
                        .unwrap();
                    d.insert("hidden".to_owned(), Value::Boolean(true));
                }
            }
        }
    }
    let mut bytes = Vec::new();
    v.to_writer_binary(&mut bytes).unwrap();
    RawReply::parse(Bytes::from(bytes)).unwrap()
}

/// An entry decode does not model: a list that holds `{stable: "user value <value>"}`.
fn unmodeled(value: u8) -> Value {
    let mut d = plist::Dictionary::new();
    d.insert(
        "stable".to_owned(),
        Value::String(format!("user value {value}")),
    );
    Value::Array(vec![Value::Dictionary(d)])
}

/// Every `stable` value in `v`, at any depth, becomes `user value <value>`.
fn rewrite_stable(v: &mut Value, value: u8) {
    match v {
        Value::Dictionary(d) => {
            for (k, x) in d.iter_mut() {
                if k == "stable" {
                    *x = Value::String(format!("user value {value}"));
                } else {
                    rewrite_stable(x, value);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| rewrite_stable(x, value)),
        _ => {}
    }
}

/// Set `iconModDate` in every dictionary nested in `d`, at any depth. A folder's `iconLists`
/// holds other items, so it is left alone.
fn stamp_nested(d: &mut plist::Dictionary, date: &Value) {
    let mut work: Vec<&mut Value> = d
        .iter_mut()
        .filter(|(k, _)| *k != "iconLists")
        .map(|(_, x)| x)
        .collect();
    while let Some(x) = work.pop() {
        match x {
            Value::Dictionary(inner) => {
                inner.insert("iconModDate".to_owned(), date.clone());
                work.extend(
                    inner
                        .iter_mut()
                        .filter(|(k, _)| *k != "iconModDate")
                        .map(|(_, y)| y),
                );
            }
            Value::Array(a) => work.extend(a.iter_mut()),
            _ => {}
        }
    }
}

/// Every dictionary in `v`, at any depth, in the reverse key order.
fn reverse_keys(v: &mut Value) {
    match v {
        Value::Dictionary(d) => {
            let mut pairs: Vec<(String, Value)> =
                d.iter().map(|(k, x)| (k.clone(), x.clone())).collect();
            pairs.reverse();
            for (_, x) in &mut pairs {
                reverse_keys(x);
            }
            *d = pairs.into_iter().collect();
        }
        Value::Array(a) => {
            for x in a {
                reverse_keys(x);
            }
        }
        _ => {}
    }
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
            v.push(Container::Folder { key: f.key(), page });
        }
    }
    v
}

/// Run `ops` on the session. An op that fails changes nothing. `library` holds the icons that
/// `to_library` took off the screen.
#[allow(clippy::too_many_lines)] // one arm per op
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
                            index: usize::from(*index),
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
                            index: usize::from(*index),
                        },
                    );
                }
            }
            Op::NewPage { item, index } => {
                if let Some(id) = pick(&ids, *item) {
                    let _ = s.move_to_new_page(&id, usize::from(*index));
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
                        index: usize::from(*index),
                    };
                    if s.from_library(icon.clone(), to).is_ok() {
                        library.retain(|i| i.id() != icon.id());
                    }
                }
            }
            Op::FromLibraryNewPage { slot, index } => {
                if let Some(icon) = pick(library, *slot)
                    && s.from_library_to_new_page(icon.clone(), usize::from(*index))
                        .is_ok()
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
            Op::NudgeFolder { folder, index } => {
                if let Some(f) = pick(&fs, *folder)
                    && let Some(at) = places(&before).get(&f.id()).copied()
                {
                    let _ = s.move_item(
                        &f.id(),
                        Place {
                            container: at.container,
                            index: usize::from(*index),
                        },
                    );
                }
            }
            Op::BesideFolder {
                item,
                folder,
                after,
            } => {
                if let (Some(id), Some(f)) = (pick(&ids, *item), pick(&fs, *folder))
                    && let Some(at) = places(&before).get(&f.id()).copied()
                {
                    let _ = s.move_item(
                        &id,
                        Place {
                            container: at.container,
                            index: at.index + usize::from(*after),
                        },
                    );
                }
            }
            Op::Reinsert { item } => {
                if let Some(id) = pick(&ids, *item)
                    && let Some(to) = places(&before).get(&id).copied()
                    && let Ok(icon) = s.to_library(&id)
                {
                    let other = flagged(&icon).unwrap_or_else(|| icon.clone());
                    if s.from_library(other, to).is_err() {
                        library.push(icon);
                    }
                }
            }
        }
    }
}

// ---- comparing layouts -------------------------------------------------------------------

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

/// Each item that is not a folder, by id.
fn contents(l: &Layout) -> BTreeMap<ItemId, Tile> {
    let mut out = BTreeMap::new();
    let tiles = l
        .dock()
        .iter()
        .map(|t| t.clone().into_tile())
        .chain(l.pages().iter().flat_map(|p| p.tiles().iter().cloned()));
    for t in tiles {
        match &t {
            Tile::Folder(f) => {
                for i in f.icons() {
                    out.insert(i.id().clone(), Tile::Icon(i.clone()));
                }
            }
            other => {
                out.insert(other.id(), t.clone());
            }
        }
    }
    out
}

/// The place of each item: its container and its index there.
fn places(l: &Layout) -> BTreeMap<ItemId, Place> {
    let mut out = BTreeMap::new();
    let at = |container, index: usize| Place { container, index };
    let folder = |f: &Folder, out: &mut BTreeMap<ItemId, Place>| {
        for (page, p) in f.pages().iter().enumerate() {
            let c = Container::Folder { key: f.key(), page };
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

// ---- the oracle --------------------------------------------------------------------------

/// A part of a layout: what replay takes whole from one side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Pages,
    Dock,
    Page(PageKey),
    Folder(FolderKey),
}

/// `v` without `iconModDate`, at any depth: the field the phone rewrites on its own. Key order
/// and value types stay.
fn without_mod_dates(v: &Value) -> Value {
    match v {
        Value::Dictionary(d) => Value::Dictionary(
            d.iter()
                .filter(|(k, _)| *k != "iconModDate")
                .map(|(k, x)| (k.clone(), without_mod_dates(x)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(without_mod_dates).collect()),
        other => other.clone(),
    }
}

/// A page's raw entries as the oracle compares them: [`without_mod_dates`], written as a binary
/// plist, which keeps key order and value types.
fn entries_bytes(entries: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    without_mod_dates(&Value::Array(entries.to_vec()))
        .to_writer_binary(&mut out)
        .unwrap();
    out
}

/// An item's dictionary as the oracle compares it: [`without_mod_dates`]. `RawDict` `==` sees
/// key order and value types.
fn kept(raw: &RawDict) -> RawDict {
    match without_mod_dates(&Value::Dictionary(raw.as_dictionary().clone())) {
        Value::Dictionary(d) => RawDict::new(d),
        _ => unreachable!("a dictionary stays one"),
    }
}

/// A folder's version: key, name, dictionary, key order and pages.
#[derive(Clone, Debug, PartialEq)]
struct FolderVersion {
    key: FolderKey,
    name: FolderName,
    rest: RawDict,
    key_order: Vec<String>,
    pages: Vec<Vec<(ItemId, RawDict)>>,
}

fn folder_version(f: &Folder) -> FolderVersion {
    FolderVersion {
        key: f.key(),
        name: f.name().clone(),
        rest: kept(f.rest()),
        key_order: f
            .key_order()
            .iter()
            .filter(|k| *k != "iconModDate")
            .cloned()
            .collect(),
        pages: f
            .pages()
            .iter()
            .map(|p| p.icons().map(|i| (i.id().clone(), kept(i.raw()))).collect())
            .collect(),
    }
}

/// An item as its part holds it. A folder in the dock or on a page is the whole folder: a read
/// can give the old key to a folder the phone made again.
#[derive(Clone, Debug, PartialEq)]
enum Item {
    Tile(ItemId, ItemKind, RawDict),
    Folder(FolderVersion),
}

fn item(t: &Tile) -> Item {
    let raw = match t {
        Tile::Folder(f) => return Item::Folder(folder_version(f)),
        Tile::Icon(i) => i.raw(),
        Tile::Widget(w) => w.raw(),
        Tile::Opaque(o) => o.raw(),
    };
    Item::Tile(t.id(), ItemKind::of(t), kept(raw))
}

/// One side's version of a part.
#[derive(Clone, Debug, PartialEq)]
enum Version {
    Pages(Vec<PageKey>),
    Dock {
        tiles: Vec<Item>,
        /// The raw entries of a dock decode did not fully model, as [`entries_bytes`] gives them.
        exact: Option<Vec<u8>>,
    },
    Page {
        tiles: Vec<Item>,
        pins: Vec<(ItemId, Cell)>,
        lock: Option<PageLock>,
        /// The raw entries of a page decode did not fully model, as [`entries_bytes`] gives them.
        exact: Option<Vec<u8>>,
    },
    Folder(FolderVersion),
}

fn versions(l: &Layout) -> BTreeMap<Part, Version> {
    let mut out = BTreeMap::new();
    out.insert(
        Part::Pages,
        Version::Pages(l.pages().iter().map(|p| p.key()).collect()),
    );
    let dock = l
        .dock()
        .iter()
        .map(|t| match t {
            DockTile::Icon(i) => item(&Tile::Icon(i.clone())),
            DockTile::Folder(f) => Item::Folder(folder_version(f)),
        })
        .collect();
    out.insert(
        Part::Dock,
        Version::Dock {
            tiles: dock,
            exact: l.dock_raw_entries().map(entries_bytes),
        },
    );
    for p in l.pages() {
        let mut pins: Vec<_> = p.pins().iter().cloned().collect();
        pins.sort();
        out.insert(
            Part::Page(p.key()),
            Version::Page {
                tiles: p.tiles().iter().map(item).collect(),
                pins,
                lock: p.lock().cloned(),
                exact: p.raw_entries().map(entries_bytes),
            },
        );
    }
    for f in folders(l) {
        out.insert(Part::Folder(f.key()), Version::Folder(folder_version(f)));
    }
    out
}

/// What a person sees an item as: its kind and display id, or its kind and whole dictionary
/// (less `iconModDate` at any depth) when it has no display id. A folder is its key. The variants keep a
/// display id apart from a dictionary that reads the same.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Who {
    Shown(ItemKind, String),
    Content(ItemKind, String),
    Folder(FolderKey),
}

fn who_raw(kind: ItemKind, raw: &RawDict, shown: Option<&str>) -> Who {
    match shown {
        Some(s) => Who::Shown(kind, s.to_owned()),
        None => Who::Content(kind, format!("{:?}", kept(raw).as_dictionary())),
    }
}

fn who_icon(i: &Icon) -> Who {
    let raw = i.raw();
    let shown = raw
        .get_str("displayIdentifier")
        .or_else(|| raw.get_str("bundleIdentifier"));
    who_raw(ItemKind::of(&Tile::Icon(i.clone())), raw, shown)
}

fn who(t: &Tile) -> Who {
    let raw = match t {
        Tile::Icon(i) => return who_icon(i),
        Tile::Folder(f) => return Who::Folder(f.key()),
        Tile::Widget(w) => w.raw(),
        Tile::Opaque(o) => o.raw(),
    };
    who_raw(ItemKind::of(t), raw, raw.get_str("displayIdentifier"))
}

fn census(l: &Layout) -> BTreeMap<Who, i64> {
    let mut out = BTreeMap::new();
    let mut add = |w: Who| *out.entry(w).or_insert(0) += 1;
    for t in l.dock() {
        let t = t.clone().into_tile();
        add(who(&t));
        if let Tile::Folder(f) = &t {
            f.icons().for_each(|i| add(who_icon(i)));
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            add(who(t));
            if let Tile::Folder(f) = t {
                f.icons().for_each(|i| add(who_icon(i)));
            }
        }
    }
    out
}

/// The parts a change names by its places and keys, and the dock or page that holds a folder
/// it names in `base` or `draft` (`held`): a page holds its folders whole. Only to check that a
/// part the result does not take from the draft is named by a conflict.
fn named(c: &Change, held: &[BTreeMap<FolderKey, Part>; 2]) -> Vec<Part> {
    let mut out = named_here(c);
    let holders: Vec<Part> = out
        .iter()
        .filter_map(|p| match p {
            Part::Folder(k) => Some(held.iter().filter_map(|h| h.get(k).copied())),
            _ => None,
        })
        .flatten()
        .collect();
    out.extend(holders);
    out
}

fn named_here(c: &Change) -> Vec<Part> {
    let of = |c: Container| match c {
        Container::Dock => Part::Dock,
        Container::Page(k) => Part::Page(k),
        Container::Folder { key, .. } => Part::Folder(key),
    };
    match c {
        Change::Edited { at, .. } => vec![of(at.container)],
        Change::Moved { from, to, .. } => vec![of(from.container), of(to.container)],
        Change::Reordered { within, .. } => vec![of(*within)],
        Change::ToLibrary { from, .. } | Change::Removed { from, .. } => vec![of(from.container)],
        Change::FromLibrary { to, .. } | Change::Added { to, .. } => vec![of(to.container)],
        Change::FolderCreated { key, at, .. } | Change::FolderEdited { key, at } => {
            vec![Part::Folder(*key), of(at.container)]
        }
        Change::FolderRenamed { key, .. } => vec![Part::Folder(*key)],
        Change::FolderDissolved { key, from } => vec![Part::Folder(*key), of(from.container)],
        Change::DockEdited => vec![Part::Dock],
        Change::PageCount { .. } => vec![Part::Pages],
        Change::PageAdded { key, .. } => vec![Part::Pages, Part::Page(*key)],
        Change::PageEdited { key, .. } => vec![Part::Page(*key)],
        Change::Pinned { page, .. } | Change::Unpinned { page, .. } => vec![Part::Page(*page)],
    }
}

/// What `replay(base, draft, fresh)` must refuse: the first view-only layout of `fresh`,
/// `draft` and `base`, in that order.
fn refusal(base: &Layout, draft: &Layout, fresh: &Layout) -> Option<ReplayRefused> {
    let ro = |l: &Layout| l.read_only().cloned();
    ro(fresh)
        .map(ReplayRefused::Fresh)
        .or_else(|| ro(draft).map(ReplayRefused::Draft))
        .or_else(|| ro(base).map(ReplayRefused::Base))
}

/// `replay(base, draft, fresh)`, checked to refuse exactly when a layout is view-only, and to
/// give the same result twice. `None` when it refused.
fn replayed(
    base: &Layout,
    draft: &Layout,
    fresh: &Layout,
) -> Result<Option<Replayed>, TestCaseError> {
    match (replay(base, draft, fresh), refusal(base, draft, fresh)) {
        (Err(e), Some(want)) => {
            prop_assert_eq!(e, want);
            Ok(None)
        }
        (Ok(r), None) => {
            prop_assert_eq!(
                &r,
                &replay(base, draft, fresh).unwrap(),
                "replay is deterministic"
            );
            Ok(Some(r))
        }
        (got, want) => Err(TestCaseError::fail(format!(
            "replay gave {got:?}, the refusal due is {want:?}"
        ))),
    }
}

/// The parts a conflict names.
fn lost_parts(l: &Lost, held: &[BTreeMap<FolderKey, Part>; 2]) -> Vec<Part> {
    match l {
        Lost::Change(c) => named(c, held),
        Lost::Part(p) => vec![match *p {
            tidy_core::Part::Pages => Part::Pages,
            tidy_core::Part::Dock => Part::Dock,
            tidy_core::Part::Page(k) => Part::Page(k),
            tidy_core::Part::Folder(k) => Part::Folder(k),
        }],
    }
}

/// The part that holds each folder: the dock or a page.
fn holders(l: &Layout) -> BTreeMap<FolderKey, Part> {
    let mut out = BTreeMap::new();
    for t in l.dock() {
        if let DockTile::Folder(f) = t {
            out.insert(f.key(), Part::Dock);
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            if let Tile::Folder(f) = t {
                out.insert(f.key(), Part::Page(p.key()));
            }
        }
    }
    out
}

fn grid_numbers(g: &Grid) -> (u8, u8, u8, u8, u8) {
    (
        g.cols,
        g.rows,
        g.dock_slots,
        g.folder_page_slots,
        g.max_pages,
    )
}

/// Conflicts are changes of the list, once each, in its order, then parts no change names, once
/// each. Returns the parts they name.
fn check_conflict_list(
    edits: &tidy_core::ChangeSet,
    held: &[BTreeMap<FolderKey, Part>; 2],
    r: &Replayed,
    text: &str,
) -> Result<BTreeSet<Part>, TestCaseError> {
    let mut at = 0;
    let mut lost: BTreeSet<Part> = BTreeSet::new();
    for c in &r.conflicts {
        match &c.lost {
            Lost::Change(change) => {
                prop_assert!(lost.is_empty(), "a change after a part: {:?}\n{}", c, text);
                let found = edits.changes()[at..].iter().position(|x| x == change);
                prop_assert!(
                    found.is_some(),
                    "a conflict that is not a change: {:?}\n{}",
                    c,
                    text
                );
                at += found.unwrap() + 1;
            }
            Lost::Part(_) => {
                let p = lost_parts(&c.lost, held)[0];
                prop_assert!(lost.insert(p), "{:?} twice\n{}", p, text);
            }
        }
    }
    Ok(r.conflicts
        .iter()
        .flat_map(|c| lost_parts(&c.lost, held))
        .collect())
}

/// A folder the user moved, where the result has it and the phone did not put it, is the folder
/// the user moved: the phone did not change it. A page the phone has locked is in the result as
/// the phone has it.
fn check_carried_and_locked(
    base: &Layout,
    draft: &Layout,
    fresh: &Layout,
    r: &Replayed,
    text: &str,
) -> Result<(), TestCaseError> {
    let (vb, vf) = (versions(base), versions(fresh));
    let (hb, hd, hf, hr) = (
        holders(base),
        holders(draft),
        holders(fresh),
        holders(&r.layout),
    );
    for (k, to) in &hd {
        let moved = hb.get(k).is_some_and(|from| from != to);
        if moved && hr.get(k) == Some(to) && hf.get(k) != Some(to) {
            let p = Part::Folder(*k);
            prop_assert!(
                vf.get(&p) == vb.get(&p),
                "folder {:?} moved after the phone changed it\n{}",
                k,
                text
            );
        }
    }

    for fp in fresh.pages().iter().filter(|p| p.lock().is_some()) {
        prop_assert!(
            r.layout.pages().iter().any(|q| q == fp),
            "locked page {:?} changed\n{}",
            fp.key(),
            text
        );
    }
    Ok(())
}

/// The merge of `base` to `draft` into `fresh` is one of the results the module docs allow.
fn check_merge(
    base: &Layout,
    draft: &Layout,
    fresh: &Layout,
    r: &Replayed,
) -> Result<(), TestCaseError> {
    let text = format!(
        "{}\nbase:\n{}draft:\n{}fresh:\n{}result:\n{}conflicts: {:?}",
        diff(base, draft).describe(&Names::for_layouts(base, draft)),
        brief(base),
        brief(draft),
        brief(fresh),
        brief(&r.layout),
        r.conflicts
    );
    let (vb, vd, vf, vr) = (
        versions(base),
        versions(draft),
        versions(fresh),
        versions(&r.layout),
    );
    let parts: BTreeSet<Part> = vb
        .keys()
        .chain(vd.keys())
        .chain(vf.keys())
        .chain(vr.keys())
        .copied()
        .collect();
    let edits = diff(base, draft);

    let held = [holders(base), holders(draft)];
    let reported = check_conflict_list(&edits, &held, r, &text)?;

    let mut both = false;
    let mut dropped: BTreeSet<Part> = BTreeSet::new();
    for p in &parts {
        let (b, d, f, got) = (vb.get(p), vd.get(p), vf.get(p), vr.get(p));
        let user = d != b;
        let phone = f != b;
        both |= user && phone;
        if user && phone {
            prop_assert!(
                reported.contains(p),
                "{:?}: both changed, not named\n{}",
                p,
                text
            );
        }
        if user && !phone {
            if r.conflicts.is_empty() {
                prop_assert!(got == d, "{:?}: not the draft's\n{}", p, text);
            } else {
                prop_assert!(got == d || got == f, "{:?}: neither side's\n{}", p, text);
            }
        } else {
            prop_assert!(got == f, "{:?}: not the phone's\n{}", p, text);
        }
        if user && got != d {
            dropped.insert(*p);
            prop_assert!(reported.contains(p), "{:?}: dropped silently\n{}", p, text);
        }
    }
    if r.conflicts.is_empty() {
        prop_assert!(!both, "a part both changed, and no conflict\n{}", text);
    }
    // A change that touches a dropped part is not kept, so it is a conflict.
    for c in &edits {
        if named(c, &held).iter().any(|p| dropped.contains(p)) {
            prop_assert!(
                r.conflicts
                    .iter()
                    .any(|x| x.lost == Lost::Change(c.clone())),
                "{:?} touches a dropped part, and no conflict\n{}",
                c,
                text
            );
        }
    }

    check_carried_and_locked(base, draft, fresh, r, &text)?;

    // A refusal keeps no edit: the result is the phone's layout.
    if !r.conflicts.is_empty() && r.layout == *fresh {
        return Ok(());
    }
    let (cb, cd, cf, cr) = (
        census(base),
        census(draft),
        census(fresh),
        census(&r.layout),
    );
    let whos: BTreeSet<&Who> = cb
        .keys()
        .chain(cd.keys())
        .chain(cf.keys())
        .chain(cr.keys())
        .collect();
    for w in whos {
        let n = |m: &BTreeMap<Who, i64>| m.get(w).copied().unwrap_or(0);
        prop_assert_eq!(n(&cr), n(&cf) + n(&cd) - n(&cb), "{:?}\n{}", w, text);
        prop_assert!(
            n(&cr) <= 1 || n(&cr) <= n(&cf),
            "{:?} shows twice\n{}",
            w,
            text
        );
    }
    prop_assert_eq!(grid_numbers(r.layout.grid()), grid_numbers(draft.grid()));
    prop_assert!(r.layout.read_only().is_none());
    Ok(())
}

// ---- the properties ----------------------------------------------------------------------

/// 256 cases, or `PROPTEST_CASES`. The RNG seed is fixed, so every OS explores the same cases;
/// `PROPTEST_RNG_SEED` picks another.
fn config() -> ProptestConfig {
    ProptestConfig {
        cases: env_number("PROPTEST_CASES", 256)
            .try_into()
            .expect("PROPTEST_CASES fits a u32"),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
            "proptest-regressions",
        ))),
        rng_seed: RngSeed::Fixed(env_number("PROPTEST_RNG_SEED", 0x00d1_ff5e)),
        ..ProptestConfig::default()
    }
}

/// The number in the environment variable `name`, else `default`. A value that is not a number
/// panics: a mistyped seed must not run the fixed cases while it claims to explore others.
fn env_number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().map_or(default, |v| {
        v.parse()
            .unwrap_or_else(|_| panic!("{name}={v:?} is not a number"))
    })
}

proptest! {
    #![proptest_config(config())]

    /// Every change of `diff(a, b)` names places the item has, and every item that changed
    /// container is named.
    #[test]
    fn diff_names_what_changed((dock, pages) in arb_state(), ops in arb_ops()) {
        let mut s = state(&dock, &pages);
        let a = s.layout().clone();
        run(&mut s, &mut library_icons(), &ops);
        let b = s.layout().clone();

        prop_assert!(diff(&a, &a).is_empty());
        prop_assert!(diff(&b, &b).is_empty());
        let cs = diff(&a, &b);
        let text = cs.describe(&Names::for_layouts(&a, &b));
        if !cs.is_empty() {
            prop_assert_eq!(text.lines().count(), cs.len());
        }
        let (pa, pb) = (places(&a), places(&b));
        let mut named_items = BTreeSet::new();
        for c in &cs {
            let (item, from, to) = match c {
                Change::Moved { item, from, to, .. } => (item, Some(*from), Some(*to)),
                Change::Reordered { item, within, from, to, .. } => (
                    item,
                    Some(Place { container: *within, index: *from }),
                    Some(Place { container: *within, index: *to }),
                ),
                Change::ToLibrary { item, from } | Change::Removed { item, from, .. } => {
                    (item, Some(*from), None)
                }
                Change::FromLibrary { item, to } | Change::Added { item, to, .. } => {
                    (item, None, Some(*to))
                }
                Change::Edited { item, at, .. } => {
                    prop_assert!(pa.contains_key(item), "{}", text);
                    prop_assert_eq!(pb.get(item).copied(), Some(*at), "{}", text);
                    continue;
                }
                _ => continue,
            };
            named_items.insert(item.clone());
            prop_assert_eq!(pa.get(item).copied(), from, "{}", text);
            prop_assert_eq!(pb.get(item).copied(), to, "{}", text);
        }
        let edited: BTreeSet<&ItemId> = cs
            .iter()
            .filter_map(|c| match c {
                Change::Edited { item, .. } => Some(item),
                _ => None,
            })
            .collect();
        let (ca, cb) = (contents(&a), contents(&b));
        for (id, t) in &ca {
            if cb.get(id).is_some_and(|u| u != t) {
                prop_assert!(edited.contains(id), "{:?} edited unnamed\n{}", id, text);
            }
        }
        let (wa, wb) = (whereabouts(&a), whereabouts(&b));
        for id in wa.keys().chain(wb.keys()) {
            if matches!(id, ItemId::Folder(_)) {
                continue;
            }
            if wa.get(id) != wb.get(id) {
                prop_assert!(named_items.contains(id), "{:?} moved unnamed\n{}", id, text);
            }
        }
    }

    /// Liveness: an unchanged phone keeps the draft, and no edits keep the phone.
    #[test]
    fn one_side_unchanged_gives_the_other((dock, pages) in arb_state_with(true), ops in arb_ops()) {
        let (mut s, a_value) = (state(&dock, &pages), value(&dock, &pages));
        let a = s.layout().clone();
        run(&mut s, &mut library_icons(), &ops);
        let b = s.layout().clone();
        if let Some(r) = a.read_only() {
            prop_assert_eq!(replay(&a, &b, &a), Err(ReplayRefused::Fresh(r.clone())));
            prop_assert_eq!(replay(&a, &a, &b), Err(ReplayRefused::Fresh(r.clone())));
            return Ok(());
        }
        let mine = replay(&a, &b, &a).unwrap();
        prop_assert_eq!(&mine.conflicts, &vec![]);
        prop_assert_eq!(brief(&mine.layout), brief(&b));
        prop_assert_eq!(&mine.layout, &b);
        let theirs = replay(&a, &a, &b).unwrap();
        prop_assert_eq!(&theirs.conflicts, &vec![]);
        prop_assert_eq!(&theirs.layout, &b);

        // The same through a session: the phone sends the bytes it sent before. Two pages
        // with the same raw items and no tiles would get new keys from a decode, so the session
        // takes the reply as the base.
        let (_, conflicts) = s
            .reread_keeping_edits(&reply_of(&a_value), Arc::new(Grid::default()))
            .unwrap();
        prop_assert_eq!(&conflicts, &vec![]);
        prop_assert_eq!(s.base(), &a);
        prop_assert_eq!(brief(s.layout()), brief(&b));
        prop_assert_eq!(s.layout(), &b);
    }

    /// Liveness: a phone that only rewrote `iconModDate`, at any depth, changed nothing. The
    /// re-read keeps every edit, with no conflict.
    #[test]
    fn a_mod_date_rewrite_keeps_every_edit(
        (dock, pages) in arb_state_with(true),
        ops in arb_ops(),
        dates in prop::collection::vec(arb_mod_date(), 1..8),
    ) {
        let (mut s, a_value) = (state(&dock, &pages), value(&dock, &pages));
        let a = s.layout().clone();
        // Two locked pages with the same raw entries get new keys on any read: not this test.
        let mut control = state(&dock, &pages);
        control.reread(&reply_of(&a_value), Arc::new(Grid::default())).unwrap();
        if a.read_only().is_some() || versions(control.base()) != versions(&a) {
            return Ok(());
        }
        run(&mut s, &mut library_icons(), &ops);
        let b = s.layout().clone();
        let (_, conflicts) = s
            .reread_keeping_edits(&phone(&a_value, &dates), Arc::new(Grid::default()))
            .unwrap();
        prop_assert_eq!(&conflicts, &vec![]);
        prop_assert_eq!(versions(s.base()), versions(&a));
        prop_assert_eq!(brief(s.layout()), brief(&b));
        prop_assert_eq!(versions(s.layout()), versions(&b));
    }

    /// `diff` and the oracle see the same changes: every part on both sides whose version
    /// changed (a page's raw entries included) is named by a change of `diff`. The page list
    /// is left out: `diff` does not report the order of pages.
    #[test]
    fn diff_names_every_changed_part(
        (dock, pages) in arb_state_with(true),
        theirs in arb_phone_edits(),
    ) {
        let a_value = value(&dock, &pages);
        let grid = || Arc::new(Grid::default());
        let mut s = Session::read(&reply_of(&a_value), grid(), &tidy_core::Looks::new()).unwrap().0;
        let a = s.layout().clone();
        if s.reread(&phone(&a_value, &theirs), grid()).is_err() {
            return Ok(());
        }
        let b = s.base().clone();
        let held = [holders(&a), holders(&b)];
        let seen: BTreeSet<Part> = diff(&a, &b).iter().flat_map(|c| named(c, &held)).collect();
        let after = versions(&b);
        for (part, v) in versions(&a) {
            if part == Part::Pages {
                continue;
            }
            if let Some(w) = after.get(&part) {
                prop_assert!(
                    v == *w || seen.contains(&part),
                    "{:?} changed and diff does not name it\n{:?}\n{:?}",
                    part, v, w
                );
            }
        }
    }

    /// The phone made its own edits with the edit ops, on the same session.
    #[test]
    fn replay_keeps_one_side_per_part(
        (dock, pages) in arb_state_with(true),
        ours in arb_ops(),
        theirs in arb_ops(),
    ) {
        let mut s = state(&dock, &pages);
        let a = s.layout().clone();
        run(&mut s, &mut library_icons(), &ours);
        let b = s.layout().clone();
        // Back to `a`, then the other edits. Keys are never made twice in one session.
        while s.undo() {}
        prop_assert_eq!(s.layout(), &a);
        run(&mut s, &mut library_icons(), &theirs);
        let c = s.layout().clone();

        let Some(r) = replayed(&a, &b, &c)? else {
            return Ok(());
        };
        check_merge(&a, &b, &c, &r)?;
    }

    /// The phone made its own edits, read back with `Session::reread_keeping_edits`.
    #[test]
    fn reread_keeping_edits_keeps_one_side_per_part(
        (dock, pages) in arb_state_with(true),
        ours in arb_ops(),
        theirs in arb_phone_edits(),
    ) {
        let (mut s, a_value) = (state(&dock, &pages), value(&dock, &pages));
        let a = s.layout().clone();
        run(&mut s, &mut library_icons(), &ours);
        let b = s.layout().clone();

        let (_, conflicts) = s
            .reread_keeping_edits(&phone(&a_value, &theirs), Arc::new(Grid::default()))
            .unwrap();
        let c = s.base().clone();
        let Some(r) = replayed(&a, &b, &c)? else {
            prop_assert_eq!(s.layout(), &c);
            prop_assert_eq!(conflicts.len(), diff(&a, &b).len());
            return Ok(());
        };
        prop_assert_eq!(&conflicts, &r.conflicts);
        prop_assert_eq!(s.layout(), &r.layout);
        check_merge(&a, &b, &c, &r)?;
    }

    /// The draft is a read too: the user's edits are made on the reply plist, so a draft can
    /// hold what no edit op makes (a folder field or key order, pages in another order, an edit
    /// on a page locked in `base`). `mirror` 0 gives the phone the user's edits, so the two sides
    /// often agree; 1 gives it the user's edits and then its own.
    #[test]
    fn three_reads_keep_one_side_per_part(
        (dock, pages) in arb_state_with(true),
        ours in arb_phone_edits(),
        theirs in arb_phone_edits(),
        mirror in 0u8..4,
    ) {
        let a_value = value(&dock, &pages);
        let theirs: Vec<PhoneEdit> = match mirror {
            0 => ours.clone(),
            1 => ours.iter().chain(&theirs).cloned().collect(),
            _ => theirs,
        };
        let base_reply = reply_of(&a_value);
        let grid = || Arc::new(Grid::default());
        let read = || Session::read(&base_reply, grid(), &tidy_core::Looks::new()).unwrap().0;
        let a = read().layout().clone();
        let reread = |edits: &[PhoneEdit]| {
            let mut s = read();
            s.reread(&phone(&a_value, edits), grid()).ok()?;
            Some(s.base().clone())
        };
        let (Some(b), Some(c)) = (reread(&ours), reread(&theirs)) else {
            return Ok(());
        };
        let Some(r) = replayed(&a, &b, &c)? else {
            return Ok(());
        };
        check_merge(&a, &b, &c, &r)?;
    }
}

fn reply_of(v: &Value) -> RawReply {
    let mut bytes = Vec::new();
    v.to_writer_binary(&mut bytes).unwrap();
    RawReply::parse(Bytes::from(bytes)).unwrap()
}

/// The oracle refuses a merge that leaves out a conflict: here each of two parts the phone
/// changed too is named by one conflict, and the result is the phone's layout.
#[test]
fn the_oracle_needs_a_conflict_for_each_dropped_part() {
    let apps = |names: &[&str]| -> Value {
        Value::Array(
            names
                .iter()
                .map(|n| app_dict(&format!("com.example.{n}")))
                .collect(),
        )
    };
    let base = reply_of(&Value::Array(vec![
        apps(&["a", "b"]),
        apps(&["x", "p", "q"]),
    ]));
    let phone = reply_of(&Value::Array(vec![
        apps(&["z", "a", "b"]),
        apps(&["x", "p", "q", "r"]),
    ]));
    let grid = || Arc::new(Grid::default());
    let mut session = Session::read(&base, grid(), &tidy_core::Looks::new())
        .unwrap()
        .0;
    let a = session.layout().clone();
    let page = a.pages()[0].key();
    let id = |n: &str| display(&format!("com.example.{n}"));
    session
        .move_item(
            &id("b"),
            Place {
                container: Container::Dock,
                index: 0,
            },
        )
        .unwrap();
    session
        .move_item(
            &id("q"),
            Place {
                container: Container::Page(page),
                index: 0,
            },
        )
        .unwrap();
    let b = session.layout().clone();
    session.reread_keeping_edits(&phone, grid()).unwrap();
    let c = session.base().clone();
    let r = replay(&a, &b, &c).unwrap();
    assert_eq!(r.conflicts.len(), 2, "{:?}", r.conflicts);
    check_merge(&a, &b, &c, &r).unwrap();
    for i in 0..r.conflicts.len() {
        let mut short = r.clone();
        short.conflicts.remove(i);
        assert!(
            check_merge(&a, &b, &c, &short).is_err(),
            "conflict {i} left out"
        );
    }
}

/// The oracle refuses a merge that drops a folder's key order and reports no conflict.
#[test]
fn the_oracle_sees_a_folder_key_order() {
    let a_value = value(&[], &[vec![Shape::Folder(vec![2]), Shape::App]]);
    let base_reply = reply_of(&a_value);
    let grid = || Arc::new(Grid::default());
    let mut s = Session::read(&base_reply, grid(), &tidy_core::Looks::new())
        .unwrap()
        .0;
    let a = s.layout().clone();
    s.reread(
        &phone(&a_value, &[PhoneEdit::FolderKeyOrder { folder: 0 }]),
        grid(),
    )
    .unwrap();
    let b = s.base().clone();
    assert_eq!(folders(&b)[0].key(), folders(&a)[0].key());
    assert_ne!(folders(&b)[0].key_order(), folders(&a)[0].key_order());
    let kept = replay(&a, &b, &a).unwrap();
    assert_eq!(kept.layout, b);
    check_merge(&a, &b, &a, &kept).unwrap();
    let dropped = Replayed {
        layout: a.clone(),
        conflicts: Vec::new(),
    };
    assert!(check_merge(&a, &b, &a, &dropped).is_err());
}

/// The census keeps a web clip without a display id apart from one whose display id reads
/// like the first one's dictionary.
#[test]
fn the_census_keeps_a_dictionary_apart_from_a_display_id() {
    let anon = clip_dict(None);
    let text = format!("{:?}", anon.as_dictionary().unwrap());
    let reply = reply_of(&Value::Array(vec![
        Value::Array(vec![]),
        Value::Array(vec![anon.clone(), clip_dict(Some(&text))]),
    ]));
    let (l, _) = read_layout(&reply).unwrap();
    let c = census(&l);
    assert_eq!(c.len(), 2, "{c:?}");
    assert!(c.values().all(|n| *n == 1));
}
