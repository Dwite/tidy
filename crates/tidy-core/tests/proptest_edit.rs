//! O§13 invariant 4: every `Layout` reachable by edits satisfies the `Layout::new` limits, and
//! edits on locked pages never change them. States are synthetic and go through `decode`, so
//! locked pages and view-only layouts come up too.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;
use tidy_core::{
    Cell, Container, DockTile, EditError, Folder, History, Icon, ItemId, KeyAlloc, Layout, Page,
    Place, Tile,
};

use common::synth::{Shape, state};
use common::{all_ids, folders};

// ---- generators --------------------------------------------------------------------------

fn arb_shape() -> impl Strategy<Value = Shape> {
    prop_oneof![
        12 => Just(Shape::App),
        1 => Just(Shape::Offloaded),
        1 => Just(Shape::WebClip),
        1 => Just(Shape::WebApp),
        1 => Just(Shape::Widget("small")),
        1 => Just(Shape::Widget("medium")),
        1 => Just(Shape::Widget("large")),
        1 => Just(Shape::Stack),
        1 => Just(Shape::OpaqueSized),
        3 => prop::collection::vec(1usize..11, 1..4).prop_map(Shape::Folder),
    ]
}

fn arb_dock_shape() -> impl Strategy<Value = Shape> {
    prop_oneof![
        16 => Just(Shape::App),
        4 => prop::collection::vec(1usize..5, 1..3).prop_map(Shape::Folder),
        // Rare: a widget in the dock makes the layout view-only.
        1 => Just(Shape::Widget("small")),
    ]
}

/// A page of shapes. One page in seven also holds an item with no known footprint, which locks it.
fn arb_page(len: impl Strategy<Value = usize>) -> impl Strategy<Value = Vec<Shape>> {
    (
        len.prop_flat_map(|n| prop::collection::vec(arb_shape(), n)),
        0u8..7,
    )
        .prop_map(|(mut p, k)| {
            if k == 0 {
                p.push(Shape::OpaqueUnsized);
            }
            p
        })
}

fn arb_state() -> impl Strategy<Value = (Vec<Shape>, Vec<Vec<Shape>>)> {
    let page_len = prop_oneof![8 => 0usize..14, 1 => 14usize..40];
    (
        prop::collection::vec(arb_dock_shape(), 0..5),
        prop::collection::vec(arb_page(page_len), 0..8),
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
    Rename { folder: usize },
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
        6 => (n.clone(), n.clone(), arb_index()).prop_map(|(item, cont, index)| Op::Move { item, cont, index }),
        2 => (n.clone(), arb_index()).prop_map(|(item, index)| Op::NewPage { item, index }),
        2 => n.clone().prop_map(|item| Op::ToLibrary { item }),
        2 => (n.clone(), n.clone(), arb_index()).prop_map(|(slot, cont, index)| Op::FromLibrary { slot, cont, index }),
        1 => (n.clone(), arb_index()).prop_map(|(slot, index)| Op::FromLibraryNewPage { slot, index }),
        2 => (n.clone(), n.clone()).prop_map(|(dragged, onto)| Op::CreateFolder { dragged, onto }),
        1 => n.clone().prop_map(|folder| Op::Rename { folder }),
        1 => n.clone().prop_map(|folder| Op::Dissolve { folder }),
        3 => (n.clone(), 0u8..32).prop_map(|(item, cell)| Op::Pin { item, cell }),
        1 => n.prop_map(|item| Op::Unpin { item }),
    ]
}

// ---- helpers -----------------------------------------------------------------------------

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

fn folder_in(f: &Folder, id: &ItemId) -> bool {
    f.id() == *id || f.icons().any(|i| i.id() == id)
}

/// The page that holds `id`, as a tile or as a folder child.
fn page_of<'a>(l: &'a Layout, id: &ItemId) -> Option<&'a Page> {
    l.pages().iter().map(|p| &**p).find(|p| {
        p.tiles().iter().any(|t| match t {
            Tile::Folder(f) => folder_in(f, id),
            other => other.id() == *id,
        })
    })
}

fn is_top_level_tile(l: &Layout, id: &ItemId) -> bool {
    l.pages()
        .iter()
        .any(|p| p.tiles().iter().any(|t| t.id() == *id))
}

fn container_page(l: &Layout, c: Container) -> Option<&Page> {
    match c {
        Container::Dock => None,
        Container::Page(k) => l.pages().iter().map(|p| &**p).find(|p| p.key() == k),
        Container::Folder { key, .. } => page_of(l, &ItemId::Folder(key)),
    }
}

fn locked(p: Option<&Page>) -> bool {
    p.is_some_and(|p| p.lock().is_some())
}

fn leaves(l: &Layout) -> BTreeSet<ItemId> {
    let folder_ids: BTreeSet<ItemId> = folders(l).iter().map(|f| f.id()).collect();
    all_ids(l)
        .into_iter()
        .filter(|i| !folder_ids.contains(i))
        .collect()
}

/// Whether the layout rebuilds to itself through `Layout::new`.
fn rebuilt(l: &Layout) -> Result<Layout, tidy_core::LayoutError> {
    Layout::new(
        l.grid().clone(),
        Arc::new(l.dock().to_vec()),
        l.pages().to_vec(),
    )
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Leaves {
    Same,
    Plus,
    Minus,
}

struct Run {
    h: History,
    keys: KeyAlloc,
    library: Vec<Icon>,
}

/// What an op touched, for the checks after it.
struct Meta {
    touches_locked: bool,
    leaf_rule: Leaves,
    pin_op: bool,
}

impl Run {
    /// Run one op. `None` when the op has nothing to act on (no item, no folder).
    #[allow(clippy::too_many_lines)] // one arm per op
    fn run_op(&mut self, op: &Op, before: &Layout) -> Option<(Result<(), EditError>, Meta)> {
        let ids = all_ids(before);
        let conts = containers(before);
        let fs = folders(before);
        let (mut touches_locked, mut leaf_rule, mut pin_op) = (false, Leaves::Same, false);

        let res: Result<(), EditError> = match op {
            Op::Move { item, cont, index } => {
                let (Some(id), Some(c)) = (pick(&ids, *item), pick(&conts, *cont)) else {
                    return None;
                };
                touches_locked = locked(page_of(before, &id)) || locked(container_page(before, c));
                let to = Place {
                    container: c,
                    index: *index,
                };
                self.h.apply(|l| l.move_item(&id, to)).map(|_| ())
            }
            Op::NewPage { item, index } => {
                let id = pick(&ids, *item)?;
                touches_locked = locked(page_of(before, &id));
                let keys = &mut self.keys;
                self.h
                    .apply(|l| l.move_to_new_page(&id, *index, keys))
                    .map(|_| ())
            }
            Op::ToLibrary { item } => {
                let id = pick(&ids, *item)?;
                touches_locked = locked(page_of(before, &id));
                leaf_rule = Leaves::Minus;
                let r = self.h.apply_with(|l| l.to_library(&id));
                r.map(|icon| self.library.push(icon))
            }
            Op::FromLibrary { slot, cont, index } => {
                let (Some(icon), Some(c)) = (pick(&self.library, *slot), pick(&conts, *cont))
                else {
                    return None;
                };
                touches_locked = locked(container_page(before, c));
                leaf_rule = Leaves::Plus;
                let to = Place {
                    container: c,
                    index: *index,
                };
                let r = self
                    .h
                    .apply(|l| l.from_library(icon.clone(), to))
                    .map(|_| ());
                if r.is_ok() {
                    self.library.retain(|i| i.id() != icon.id());
                }
                r
            }
            Op::FromLibraryNewPage { slot, index } => {
                let icon = pick(&self.library, *slot)?;
                leaf_rule = Leaves::Plus;
                let keys = &mut self.keys;
                let r = self
                    .h
                    .apply(|l| l.from_library_to_new_page(icon.clone(), *index, keys))
                    .map(|_| ());
                if r.is_ok() {
                    self.library.retain(|i| i.id() != icon.id());
                }
                r
            }
            Op::CreateFolder { dragged, onto } => {
                let (Some(a), Some(b)) = (pick(&ids, *dragged), pick(&ids, *onto)) else {
                    return None;
                };
                touches_locked = locked(page_of(before, &a)) || locked(page_of(before, &b));
                let keys = &mut self.keys;
                self.h
                    .apply(|l| l.create_folder(&a, &b, "New", keys))
                    .map(|_| ())
            }
            Op::Rename { folder } => {
                let f = pick(&fs, *folder)?;
                touches_locked = locked(page_of(before, &f.id()));
                let key = f.key();
                self.h
                    .apply(|l| l.rename_folder(key, "Renamed"))
                    .map(|_| ())
            }
            Op::Dissolve { folder } => {
                let f = pick(&fs, *folder)?;
                touches_locked = locked(page_of(before, &f.id()));
                let key = f.key();
                self.h.apply(|l| l.dissolve_folder(key)).map(|_| ())
            }
            Op::Pin { item, cell } => {
                let id = pick(&ids, *item)?;
                pin_op = true;
                touches_locked = is_top_level_tile(before, &id) && locked(page_of(before, &id));
                let cell = Cell::new(*cell).unwrap();
                self.h.apply(|l| l.pin(&id, cell)).map(|_| ())
            }
            Op::Unpin { item } => {
                let id = pick(&ids, *item)?;
                pin_op = true;
                touches_locked = is_top_level_tile(before, &id) && locked(page_of(before, &id));
                self.h.apply(|l| l.unpin(&id)).map(|_| ())
            }
        };
        Some((
            res,
            Meta {
                touches_locked,
                leaf_rule,
                pin_op,
            },
        ))
    }

    fn step(&mut self, op: &Op) {
        let before = self.h.layout().clone();
        let Some((res, meta)) = self.run_op(op, &before) else {
            return;
        };
        let Meta {
            touches_locked,
            leaf_rule,
            pin_op,
        } = meta;
        if before.read_only().is_some() {
            assert!(res.is_err(), "a view-only layout accepted {op:?}");
        }
        if let Err(e) = res {
            assert_eq!(
                self.h.layout(),
                &before,
                "failed edit changed the layout: {e}"
            );
            if touches_locked && !pin_op {
                assert!(
                    matches!(e, EditError::Locked(_) | EditError::SameItem(_))
                        || before.read_only().is_some(),
                    "locked page touched, got {e:?} for {op:?}"
                );
            }
            return;
        }
        // The edit succeeded.
        assert!(
            !touches_locked,
            "{op:?} touched a locked page and succeeded"
        );
        let after = self.h.layout().clone();
        assert!(before.read_only().is_none());
        assert!(after.read_only().is_none());
        assert_eq!(
            rebuilt(&after).as_ref(),
            Ok(&after),
            "{op:?} left a layout that breaks a limit"
        );
        assert!(after.pages().iter().all(|p| !p.tiles().is_empty()));
        for p in before.pages().iter().filter(|p| p.lock().is_some()) {
            let same = after
                .pages()
                .iter()
                .find(|q| q.key() == p.key())
                .unwrap_or_else(|| panic!("locked page vanished after {op:?}"));
            assert!(Arc::ptr_eq(p, same), "locked page changed after {op:?}");
        }
        let (b, a) = (leaves(&before), leaves(&after));
        match leaf_rule {
            Leaves::Same => assert_eq!(b, a, "{op:?} changed the icons"),
            Leaves::Minus => {
                assert_eq!(a.len() + 1, b.len());
                assert!(a.is_subset(&b));
            }
            Leaves::Plus => {
                assert_eq!(a.len(), b.len() + 1);
                assert!(b.is_subset(&a));
            }
        }
        // Undo and redo are exact.
        assert!(self.h.undo());
        assert_eq!(self.h.layout(), &before);
        assert!(self.h.redo());
        assert_eq!(self.h.layout(), &after);
    }
}

// ---- properties --------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(256),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..ProptestConfig::default()
    })]

    /// Invariant 4.
    #[test]
    fn edits_keep_every_limit_and_never_touch_locked_pages(
        (dock, pages) in arb_state(),
        ops in prop::collection::vec(arb_op(), 1..40),
    ) {
        let (layout, keys) = state(&dock, &pages);
        let mut run = Run { h: History::new(layout), keys, library: Vec::new() };
        for op in &ops {
            run.step(op);
        }
    }

    /// A decode that is not view-only is already a checked layout.
    #[test]
    fn an_editable_decode_passes_layout_new((dock, pages) in arb_state()) {
        let (layout, _) = state(&dock, &pages);
        if layout.read_only().is_none() {
            let r = rebuilt(&layout);
            prop_assert_eq!(r.as_ref(), Ok(&layout));
        }
    }
}

#[test]
fn dock_tile_type_is_exercised() {
    // Keeps the `DockTile` import honest: the generator can put a folder in the dock.
    let (l, _) = state(&[Shape::Folder(vec![2])], &[vec![Shape::App]]);
    assert!(matches!(l.dock()[0], DockTile::Folder(_)));
}
