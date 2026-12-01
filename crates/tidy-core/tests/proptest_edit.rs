//! O§13 invariant 4: every `Layout` reachable by edits satisfies the `Layout::new` limits, and
//! edits on locked pages never change them. States are synthetic and go through `decode`, so
//! locked pages and view-only layouts come up too: items with no footprint, bare strings,
//! folders without pages. Full pages and layouts at the page limit come up as well.
//!
//! Every op goes through one `Session`: edits, undo, redo and re-reads. Across the whole run no
//! page or folder key is handed out twice (G5): a key that appears is either in the layout just
//! before or one no layout of the run has held. Undo and redo only bring back earlier layouts,
//! and a re-read only brings back keys of the base (the last read). A re-read of the same reply
//! as the base keeps exactly the keys a re-read with no edits keeps: the draft takes no part.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;
use tidy_core::{
    Cell, Container, DockTile, EditError, Folder, FolderKey, Grid, Icon, ItemId, Layout, Page,
    PageKey, Place, RawReply, Session, Tile,
};

use common::synth::{Shape, reply, state};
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
        // Rare: a widget or a folder without pages in the dock makes the layout view-only.
        1 => Just(Shape::Widget("small")),
        1 => Just(Shape::Folder(vec![])),
    ]
}

/// A page of shapes. About one page in five also holds an item that locks it: an item with no
/// known footprint, a bare string, or a folder without pages.
fn arb_page(len: impl Strategy<Value = usize>) -> impl Strategy<Value = Vec<Shape>> {
    (
        len.prop_flat_map(|n| prop::collection::vec(arb_shape(), n)),
        0u8..15,
        any::<prop::sample::Index>(),
    )
        .prop_map(|(mut p, k, at)| {
            let breaker = match k {
                0 | 1 => Shape::OpaqueUnsized,
                2 => Shape::Bare,
                3 => Shape::Folder(vec![]),
                _ => return p,
            };
            p.insert(at.index(p.len() + 1), breaker);
            p
        })
}

/// A page that fills all 24 cells and still places: widgets first, then 1x1 tiles.
fn arb_full_page() -> impl Strategy<Value = Vec<Shape>> {
    let widgets = prop_oneof![
        Just(vec![]),
        Just(vec![Shape::Widget("small")]),
        Just(vec![Shape::Widget("small"), Shape::Widget("small")]),
        Just(vec![Shape::Widget("medium")]),
        Just(vec![Shape::Stack, Shape::Widget("small")]),
        Just(vec![Shape::Widget("large")]),
        Just(vec![Shape::Widget("large"), Shape::Widget("medium")]),
    ];
    widgets.prop_flat_map(|w| {
        let cells: usize = w
            .iter()
            .map(|s| match s {
                Shape::Widget("large") => 16,
                Shape::Widget("medium") | Shape::Stack => 8,
                _ => 4,
            })
            .sum();
        let one = prop_oneof![
            6 => Just(Shape::App),
            1 => Just(Shape::WebClip),
            1 => prop::collection::vec(1usize..10, 1..3).prop_map(Shape::Folder),
        ];
        prop::collection::vec(one, 24 - cells).prop_map(move |rest| {
            let mut p = w.clone();
            p.extend(rest);
            p
        })
    })
}

fn arb_any_page() -> impl Strategy<Value = Vec<Shape>> {
    let page_len = prop_oneof![8 => 0usize..14, 1 => 14usize..40];
    prop_oneof![
        8 => arb_page(page_len),
        2 => arb_full_page(),
        1 => Just(vec![Shape::Bare]),
    ]
}

fn arb_state() -> impl Strategy<Value = (Vec<Shape>, Vec<Vec<Shape>>)> {
    // 14 to 16 pages: at the page limit, one under, and one over (view-only).
    let pages = prop_oneof![6 => 0usize..8, 1 => 14usize..17];
    (
        prop::collection::vec(arb_dock_shape(), 0..5),
        pages.prop_flat_map(|n| prop::collection::vec(arb_any_page(), n)),
    )
}

#[derive(Clone, Debug)]
enum Op {
    Move {
        item: usize,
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
    Undo,
    Redo,
    /// Read the phone again: the first state (`alt == false`, the phone never took the edits) or
    /// a second, unrelated state.
    Reread {
        alt: bool,
    },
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
        3 => Just(Op::Undo),
        1 => Just(Op::Redo),
        1 => any::<bool>().prop_map(|alt| Op::Reread { alt }),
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
            v.push(Container::Folder { key: f.key(), page });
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

fn page_keys(l: &Layout) -> BTreeSet<PageKey> {
    l.pages().iter().map(|p| p.key()).collect()
}

fn folder_keys(l: &Layout) -> BTreeSet<FolderKey> {
    folders(l).iter().map(|f| f.key()).collect()
}

fn leaves(l: &Layout) -> BTreeSet<ItemId> {
    let folder_ids: BTreeSet<ItemId> = folders(l).iter().map(|f| f.id()).collect();
    all_ids(l)
        .into_iter()
        .filter(|i| !folder_ids.contains(i))
        .collect()
}

/// For each page and each folder of `after`, in reading order, the position in `base` of the
/// page or folder whose key it took, if any.
fn kept(base: &Layout, after: &Layout) -> (Vec<Option<usize>>, Vec<Option<usize>>) {
    let base_pages: Vec<PageKey> = base.pages().iter().map(|p| p.key()).collect();
    let base_folders: Vec<FolderKey> = folders(base).iter().map(|f| f.key()).collect();
    (
        after
            .pages()
            .iter()
            .map(|p| base_pages.iter().position(|k| *k == p.key()))
            .collect(),
        folders(after)
            .iter()
            .map(|f| base_folders.iter().position(|k| *k == f.key()))
            .collect(),
    )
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
    session: Session,
    /// The first state and a second one, for re-reads.
    replies: [RawReply; 2],
    /// The index in `replies` of the last read.
    base_reply: usize,
    library: Vec<Icon>,
    /// What undo and redo must bring back, kept apart from the session.
    undo: Vec<Layout>,
    redo: Vec<Layout>,
    /// Every key any layout of this run has held.
    seen_pages: BTreeSet<PageKey>,
    seen_folders: BTreeSet<FolderKey>,
}

/// What an op touched, for the checks after it.
struct Meta {
    touches_locked: bool,
    leaf_rule: Leaves,
    pin_op: bool,
    adds: Adds,
}

/// The key an op adds when it succeeds.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Adds {
    Nothing,
    Page,
    Folder,
}

impl Run {
    /// Run one op. `None` when the op has nothing to act on (no item, no folder).
    #[allow(clippy::too_many_lines)] // one arm per op
    fn run_op(&mut self, op: &Op, before: &Layout) -> Option<(Result<(), EditError>, Meta)> {
        let ids = all_ids(before);
        let conts = containers(before);
        let fs = folders(before);
        let (mut touches_locked, mut leaf_rule, mut pin_op) = (false, Leaves::Same, false);
        let mut adds = Adds::Nothing;

        let res: Result<(), EditError> = match op {
            Op::Move { item, cont, index } => {
                let (Some(id), Some(c)) = (pick(&ids, *item), pick(&conts, *cont)) else {
                    return None;
                };
                touches_locked = locked(page_of(before, &id)) || locked(container_page(before, c));
                let to = Place {
                    container: c,
                    index: usize::from(*index),
                };
                self.session.move_item(&id, to).map(|_| ())
            }
            Op::NewPage { item, index } => {
                let id = pick(&ids, *item)?;
                touches_locked = locked(page_of(before, &id));
                adds = Adds::Page;
                self.session
                    .move_to_new_page(&id, usize::from(*index))
                    .map(|_| ())
            }
            Op::ToLibrary { item } => {
                let id = pick(&ids, *item)?;
                touches_locked = locked(page_of(before, &id));
                leaf_rule = Leaves::Minus;
                let r = self.session.to_library(&id);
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
                    index: usize::from(*index),
                };
                let r = self.session.from_library(icon.clone(), to).map(|_| ());
                if r.is_ok() {
                    self.library.retain(|i| i.id() != icon.id());
                }
                r
            }
            Op::FromLibraryNewPage { slot, index } => {
                let icon = pick(&self.library, *slot)?;
                leaf_rule = Leaves::Plus;
                adds = Adds::Page;
                let r = self
                    .session
                    .from_library_to_new_page(icon.clone(), usize::from(*index))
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
                adds = Adds::Folder;
                self.session.create_folder(&a, &b, "New").map(|_| ())
            }
            Op::Rename { folder } => {
                let f = pick(&fs, *folder)?;
                touches_locked = locked(page_of(before, &f.id()));
                let key = f.key();
                self.session.rename_folder(key, "Renamed").map(|_| ())
            }
            Op::Dissolve { folder } => {
                let f = pick(&fs, *folder)?;
                touches_locked = locked(page_of(before, &f.id()));
                let key = f.key();
                self.session.dissolve_folder(key).map(|_| ())
            }
            Op::Pin { item, cell } => {
                let id = pick(&ids, *item)?;
                pin_op = true;
                touches_locked = is_top_level_tile(before, &id) && locked(page_of(before, &id));
                let cell = Cell::new(*cell).unwrap();
                self.session.pin(&id, cell).map(|_| ())
            }
            Op::Unpin { item } => {
                let id = pick(&ids, *item)?;
                pin_op = true;
                touches_locked = is_top_level_tile(before, &id) && locked(page_of(before, &id));
                self.session.unpin(&id).map(|_| ())
            }
            Op::Undo | Op::Redo | Op::Reread { .. } => return None,
        };
        Some((
            res,
            Meta {
                touches_locked,
                leaf_rule,
                pin_op,
                adds,
            },
        ))
    }

    fn step(&mut self, op: &Op) {
        let before = self.session.layout().clone();
        let base = self.session.base().clone();
        match op {
            Op::Undo => self.undo_or_redo(true),
            Op::Redo => self.undo_or_redo(false),
            Op::Reread { alt } => self.reread(*alt),
            _ => self.edit(op),
        }
        let after = self.session.layout().clone();
        let restored = matches!(op, Op::Undo | Op::Redo);
        let from_base = matches!(op, Op::Reread { .. }).then_some(&base);
        self.check_keys(&before, from_base, &after, restored, op);
    }

    /// No key is handed out twice in the run. Only undo and redo may bring back a key the
    /// layout just before did not hold: it belongs to the layout they restore. A re-read may
    /// bring back a key of `base`: the phone still has that page or folder.
    fn check_keys(
        &mut self,
        before: &Layout,
        base: Option<&Layout>,
        after: &Layout,
        restored: bool,
        op: &Op,
    ) {
        if !restored {
            let mut held_pages = page_keys(before);
            let mut held_folders = folder_keys(before);
            if let Some(b) = base {
                held_pages.extend(page_keys(b));
                held_folders.extend(folder_keys(b));
            }
            for k in page_keys(after).difference(&held_pages) {
                assert!(
                    !self.seen_pages.contains(k),
                    "{op:?} handed out page key {k:?} again"
                );
            }
            for k in folder_keys(after).difference(&held_folders) {
                assert!(
                    !self.seen_folders.contains(k),
                    "{op:?} handed out folder key {k:?} again"
                );
            }
        }
        self.seen_pages.extend(page_keys(after));
        self.seen_folders.extend(folder_keys(after));
    }

    fn undo_or_redo(&mut self, undo: bool) {
        let current = self.session.layout().clone();
        let (from, to) = if undo {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let stepped = if undo {
            self.session.undo()
        } else {
            self.session.redo()
        };
        assert_eq!(stepped, !from.is_empty());
        if let Some(expected) = from.pop() {
            assert_eq!(self.session.layout(), &expected);
            to.push(current);
        } else {
            assert_eq!(self.session.layout(), &current);
        }
    }

    fn reread(&mut self, alt: bool) {
        let r = &self.replies[usize::from(alt)];
        let base = self.session.base().clone();
        self.session
            .reread(r, Arc::new(Grid::default()))
            .expect("a synthetic state decodes");
        if usize::from(alt) == self.base_reply {
            // Same reply as the base: keep what a session with no edits keeps.
            let mut fresh = Session::read(r, Arc::new(Grid::default()), &tidy_core::Looks::new())
                .unwrap()
                .0;
            let fresh_base = fresh.layout().clone();
            fresh.reread(r, Arc::new(Grid::default())).unwrap();
            assert_eq!(
                kept(&base, self.session.layout()),
                kept(&fresh_base, fresh.layout()),
                "the draft changed which keys a re-read of the same reply keeps"
            );
        }
        self.base_reply = usize::from(alt);
        let l = self.session.layout();
        assert_eq!(self.session.base(), l);
        if l.read_only().is_none() {
            assert_eq!(rebuilt(l).as_ref(), Ok(l), "a re-read breaks a limit");
        }
        assert!(!self.session.can_undo() && !self.session.can_redo());
        self.undo.clear();
        self.redo.clear();
    }

    fn edit(&mut self, op: &Op) {
        let before = self.session.layout().clone();
        let Some((res, meta)) = self.run_op(op, &before) else {
            return;
        };
        let Meta {
            touches_locked,
            leaf_rule,
            pin_op,
            adds,
        } = meta;
        if before.read_only().is_some() {
            assert!(res.is_err(), "a view-only layout accepted {op:?}");
        }
        if let Err(e) = res {
            assert_eq!(
                self.session.layout(),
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
        let after = self.session.layout().clone();
        assert!(before.read_only().is_none());
        assert!(after.read_only().is_none());
        assert_eq!(
            rebuilt(&after).as_ref(),
            Ok(&after),
            "{op:?} left a layout that breaks a limit"
        );
        assert!(
            after
                .pages()
                .iter()
                .all(|p| p.lock().is_some() || !p.tiles().is_empty()),
            "{op:?} left an empty page"
        );
        // Only a new-page op adds a page key, and only `create_folder` adds a folder key. That the
        // key is new to the whole run is checked in `check_keys`.
        let added_pages = page_keys(&after).difference(&page_keys(&before)).count();
        let added_folders = folder_keys(&after)
            .difference(&folder_keys(&before))
            .count();
        assert_eq!(
            added_pages,
            usize::from(adds == Adds::Page),
            "{op:?} added page keys"
        );
        assert_eq!(
            added_folders,
            usize::from(adds == Adds::Folder),
            "{op:?} added folder keys"
        );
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
        assert!(self.session.undo());
        assert_eq!(self.session.layout(), &before);
        assert!(self.session.redo());
        assert_eq!(self.session.layout(), &after);
        self.undo.push(before);
        self.redo.clear();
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
        (alt_dock, alt_pages) in arb_state(),
        ops in prop::collection::vec(arb_op(), 1..40),
    ) {
        let session = state(&dock, &pages);
        let layout = session.layout();
        let mut run = Run {
            seen_pages: page_keys(layout),
            seen_folders: folder_keys(layout),
            session,
            replies: [reply(&dock, &pages), reply(&alt_dock, &alt_pages)],
            base_reply: 0,
            library: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
        };
        for op in &ops {
            run.step(op);
        }
    }

    /// A decode that is not view-only is already a checked layout.
    #[test]
    fn an_editable_decode_passes_layout_new((dock, pages) in arb_state()) {
        let session = state(&dock, &pages);
        let layout = session.layout();
        if layout.read_only().is_none() {
            let r = rebuilt(layout);
            prop_assert_eq!(r.as_ref(), Ok(layout));
        }
    }
}

#[test]
fn dock_tile_type_is_exercised() {
    // Keeps the `DockTile` import honest: the generator can put a folder in the dock.
    let s = state(&[Shape::Folder(vec![2])], &[vec![Shape::App]]);
    assert!(matches!(s.layout().dock()[0], DockTile::Folder(_)));
}
