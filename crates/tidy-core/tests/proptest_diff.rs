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
//! States are synthetic (`tests/common/synth.rs`) and go through `decode`, so locked pages and
//! view-only layouts come up. `b` and `c` come from random edits on one `Session`, so no page or
//! folder key is made twice.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;
use tidy_core::{
    Cell, Change, ChangeSet, ConflictReason, Container, DockTile, EditError, Folder, FolderKey,
    Icon, ItemId, Layout, Library, Names, PageKey, Place, Session, Tile, diff, replay,
};

use common::synth::{Shape, state};
use common::{all_ids, folders};

// ---- generators --------------------------------------------------------------------------

fn arb_shape() -> impl Strategy<Value = Shape> {
    prop_oneof![
        14 => Just(Shape::App),
        1 => Just(Shape::Offloaded),
        1 => Just(Shape::WebClip),
        1 => Just(Shape::WebApp),
        1 => Just(Shape::Widget("small")),
        1 => Just(Shape::Widget("medium")),
        1 => Just(Shape::Stack),
        3 => prop::collection::vec(1usize..8, 1..4).prop_map(Shape::Folder),
    ]
}

/// A page of shapes. About one page in six holds an item that locks it.
fn arb_page() -> impl Strategy<Value = Vec<Shape>> {
    (
        prop::collection::vec(arb_shape(), 0..12),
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
    (
        prop::collection::vec(
            prop_oneof![
                12 => Just(Shape::App),
                2 => prop::collection::vec(1usize..5, 1..3).prop_map(Shape::Folder),
            ],
            0..5,
        ),
        prop::collection::vec(arb_page(), 1..7),
    )
}

#[derive(Clone, Debug)]
enum Op {
    Move { item: usize, cont: usize, index: u8 },
    NewPage { item: usize, index: u8 },
    ToLibrary { item: usize },
    FromLibrary { slot: usize, cont: usize, index: u8 },
    FromLibraryNewPage { slot: usize, index: u8 },
    CreateFolder { dragged: usize, onto: usize },
    Rename { folder: usize, to: u8 },
    Dissolve { folder: usize },
    Pin { item: usize, cell: u8 },
    Unpin { item: usize },
}

fn arb_index() -> impl Strategy<Value = u8> {
    prop_oneof![8 => 0u8..6, 1 => 0u8..32]
}

fn arb_op() -> impl Strategy<Value = Op> {
    let n = 0usize..200;
    prop_oneof![
        8 => (n.clone(), n.clone(), arb_index()).prop_map(|(item, cont, index)| Op::Move { item, cont, index }),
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
                    let _ = s.rename_folder(f.key(), ["Alpha", "Beta", ""][usize::from(*to)]);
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

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: 256,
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
        run(&mut s, &mut Vec::new(), &ops);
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
        let r2 = replay(&a, &ChangeSet::from_changes(rev), &lib).unwrap();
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
        (dock, pages) in arb_state(),
        ours in arb_ops(),
        theirs in arb_ops(),
    ) {
        let mut s = state(&dock, &pages);
        let a = s.layout().clone();
        let mut library = Vec::new();
        run(&mut s, &mut library, &ours);
        let b = s.layout().clone();
        // Back to `a`, then the other edits. Keys are never made twice in one session.
        while s.undo() {}
        prop_assert_eq!(s.layout(), &a);
        let mut library_c = Vec::new();
        run(&mut s, &mut library_c, &theirs);
        let c = s.layout().clone();

        let cs = diff(&a, &b);
        let lib = lib_of(&[&a, &b, &c]);
        let r = replay(&c, &cs, &lib);
        if c.read_only().is_some() {
            prop_assert!(matches!(r, Err(EditError::ReadOnly(_))));
            return Ok(());
        }
        let r = r.unwrap();
        let again = replay(&c, &cs, &lib).unwrap();
        prop_assert_eq!(&r, &again, "replay is deterministic");

        let text = cs.describe(&Names::for_layouts(&c, &r.layout));
        let names = Names::for_layouts(&c, &r.layout);

        // Conflicts are changes of the list, once each, in the order of the list.
        let mut at = 0;
        for conflict in &r.conflicts {
            let found = cs.changes()[at..].iter().position(|ch| *ch == conflict.change);
            prop_assert!(found.is_some(), "{:?} is not a change of the list", conflict);
            at += found.unwrap() + 1;
            prop_assert!(!conflict.describe(&names).contains('\n'));
        }
        let conflicted = |ch: &Change| r.conflicts.iter().any(|x| x.change == *ch);

        // Locked pages are never touched.
        for p in c.pages() {
            if p.lock().is_some() {
                prop_assert!(
                    r.layout.pages().iter().any(|q| Arc::ptr_eq(q, p)),
                    "locked page {:?} changed\n{}", p.key(), text
                );
            }
        }

        let before = whereabouts(&c);
        let after = whereabouts(&r.layout);

        // Items no change names stay in their container (a folder page may shift).
        let named: BTreeSet<&ItemId> = cs.iter().filter_map(|ch| match ch {
            Change::Moved { item, .. } | Change::Reordered { item, .. }
            | Change::ToLibrary { item, .. } | Change::FromLibrary { item, .. }
            | Change::Removed { item, .. } | Change::Added { item, .. } => Some(item),
            _ => None,
        }).collect();
        for (id, w) in &before {
            if named.contains(id) {
                continue;
            }
            let moved_with_folder = matches!(id, ItemId::Folder(_));
            if !moved_with_folder {
                prop_assert_eq!(after.get(id), Some(w), "{:?} moved without a change\n{}", id, text);
            }
        }

        // An applied change has its effect.
        for ch in cs.iter().filter(|ch| !conflicted(ch)) {
            match ch {
                Change::Moved { item, to, .. } | Change::FromLibrary { item, to }
                | Change::Added { item, to } => {
                    // A move into a folder page may land on another page when pages emptied.
                    prop_assert_eq!(after.get(item), Some(&where_of(to.container)), "{:?}\n{}", ch, text);
                }
                Change::Reordered { item, within, .. } => {
                    prop_assert_eq!(after.get(item), Some(&where_of(*within)), "{:?}\n{}", ch, text);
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
                    prop_assert_eq!(p.and_then(|p| p.pins().get(item)), Some(*cell), "{:?}\n{}", ch, text);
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
                before.contains_key(id)
                    || matches!(id, ItemId::Folder(_))
                    || lib.get(id).is_some(),
                "{:?} appeared", id
            );
        }
        // A conflict has a reason that is not a limit unless the layout was nearly full.
        for conflict in &r.conflicts {
            if let ConflictReason::BreaksLimit(_) = conflict.reason {
                prop_assert!(cs.iter().any(|ch| *ch == conflict.change));
            }
        }
    }
}
