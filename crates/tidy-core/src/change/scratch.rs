//! The scratch copy of a layout that `replay` edits: folders and pages that may be empty while
//! items move, and a way to find, take and put items.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::{Identity, ItemKind, small};
use crate::edit::{Container, Place};
use crate::id::{AnonId, FolderKey, ItemId, PageKey};
use crate::item::{Folder, FolderName, FolderPage, Icon, Shape, Tile};
use crate::layout::{Grid, Layout, Page, Pins};
use crate::nonempty::NonEmptyVec;
use crate::place::{PlaceError, place_by};
use crate::raw::RawDict;

/// A folder while it is edited. Unlike [`Folder`] it may have no icons on a page, or no page at
/// all: an item that leaves does not take its folder with it until the end, because another
/// change may still put an icon in.
#[derive(Debug)]
pub(super) struct SFolder {
    pub(super) key: FolderKey,
    pub(super) name: FolderName,
    pub(super) rest: RawDict,
    pub(super) key_order: Arc<[String]>,
    pub(super) pages: Vec<Vec<Icon>>,
}

impl SFolder {
    pub(super) fn position(&self, id: &ItemId) -> Option<(usize, usize)> {
        self.pages
            .iter()
            .enumerate()
            .find_map(|(p, icons)| icons.iter().position(|i| i.id == *id).map(|i| (p, i)))
    }

    pub(super) fn icon_count(&self) -> usize {
        self.pages.iter().map(Vec::len).sum()
    }

    /// See [`Scratch::compact_folders`].
    pub(super) fn compact(&mut self, bound: Option<&HashSet<usize>>) {
        let mut rank = 0;
        self.pages.retain(|p| {
            let keep = !p.is_empty() || bound.is_some_and(|b| b.contains(&rank));
            if keep {
                rank += 1;
            }
            keep
        });
    }
}

#[derive(Debug)]
pub(super) enum Slot {
    /// An icon, widget or opaque item. Never a folder.
    Tile(Tile),
    Folder(SFolder),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Held {
    Folder,
    Icon,
    /// A widget or an opaque item.
    Other,
}

impl Held {
    pub(super) fn of(t: &Tile) -> Self {
        match t {
            Tile::Icon(_) => Held::Icon,
            Tile::Folder(_) => Held::Folder,
            Tile::Widget(_) | Tile::Opaque(_) => Held::Other,
        }
    }
}

impl Slot {
    pub(super) fn from_tile(t: Tile) -> Self {
        match t {
            Tile::Folder(f) => Slot::Folder(SFolder {
                key: f.key,
                name: f.name,
                rest: f.rest,
                key_order: f.key_order,
                pages: f.pages.into_iter().map(|p| p.0.into_vec()).collect(),
            }),
            other => Slot::Tile(other),
        }
    }

    pub(super) fn id(&self) -> ItemId {
        match self {
            Slot::Tile(t) => t.id(),
            Slot::Folder(f) => ItemId::Folder(f.key),
        }
    }

    pub(super) fn held(&self) -> Held {
        match self {
            Slot::Tile(t) => Held::of(t),
            Slot::Folder(_) => Held::Folder,
        }
    }

    pub(super) fn folder(&self) -> Option<&SFolder> {
        match self {
            Slot::Folder(f) => Some(f),
            Slot::Tile(_) => None,
        }
    }

    pub(super) fn shape(&self) -> Option<Shape> {
        match self {
            Slot::Tile(t) => t.shape(),
            Slot::Folder(_) => Some(Shape::S1x1),
        }
    }

    /// The tile, or `None` for a folder that holds no icon.
    pub(super) fn into_tile(self) -> Option<Tile> {
        match self {
            Slot::Tile(t) => Some(t),
            Slot::Folder(f) => {
                let pages: Vec<FolderPage> = f
                    .pages
                    .into_iter()
                    .filter_map(|p| NonEmptyVec::new(p).map(FolderPage))
                    .collect();
                (!pages.is_empty()).then_some(Tile::Folder(Folder {
                    key: f.key,
                    name: f.name,
                    pages,
                    rest: f.rest,
                    key_order: f.key_order,
                }))
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct SPage {
    pub(super) arc: Arc<Page>,
    pub(super) key: PageKey,
    pub(super) slots: Vec<Slot>,
    pub(super) pins: Pins,
    /// Changed since `open`. A page that did not change keeps its `Arc`.
    pub(super) dirty: bool,
    /// Set on a page that `before` did not have: its position among the final pages.
    pub(super) fresh_at: Option<usize>,
}

impl SPage {
    pub(super) fn new(arc: Arc<Page>, fresh_at: Option<usize>) -> Self {
        Self {
            key: arc.key(),
            slots: arc.tiles().iter().cloned().map(Slot::from_tile).collect(),
            pins: arc.pins().clone(),
            dirty: false,
            fresh_at,
            arc,
        }
    }

    pub(super) fn locked(&self) -> bool {
        self.arc.lock().is_some()
    }

    /// Whether the slots for which `keep` holds place on the grid with the page's pins.
    pub(super) fn fits(&self, grid: &Grid, keep: impl Fn(usize) -> bool) -> Result<(), PlaceError> {
        let kept: Vec<usize> = (0..self.slots.len()).filter(|&i| keep(i)).collect();
        place_by(
            grid,
            kept.len(),
            |i| self.slots[kept[i]].shape(),
            |id| kept.iter().position(|&j| self.slots[j].id() == *id),
            &self.pins,
        )
        .map(|_| ())
    }
}

/// The display id an item was read with, before decode made a repeated one anonymous.
fn shown_id(t: &Tile) -> Option<&str> {
    match t {
        Tile::Icon(i) => shown_icon_id(i),
        Tile::Widget(w) => Some(w.display().as_str()),
        Tile::Opaque(o) => o.raw().get_str("displayIdentifier"),
        Tile::Folder(_) => None,
    }
}

/// As `icon_display_id`: `displayIdentifier`, else `bundleIdentifier`.
fn shown_icon_id(i: &Icon) -> Option<&str> {
    i.raw()
        .get_str("displayIdentifier")
        .or_else(|| i.raw().get_str("bundleIdentifier"))
}

/// What the phone shows the item as. `None` for a folder: its key is its identity.
pub(super) fn identity(t: &Tile) -> Option<Identity> {
    let raw = match t {
        Tile::Folder(_) => return None,
        Tile::Icon(i) => i.raw(),
        Tile::Widget(w) => w.raw(),
        Tile::Opaque(o) => o.raw(),
    };
    Some(match shown_id(t) {
        Some(s) => Identity::Shown(Arc::from(s)),
        None => Identity::Content(AnonId::from_hash(raw.content_hash(), 0).base()),
    })
}

fn icon_identity(i: &Icon) -> Identity {
    match shown_icon_id(i) {
        Some(s) => Identity::Shown(Arc::from(s)),
        None => Identity::Content(AnonId::from_hash(i.raw().content_hash(), 0).base()),
    }
}

impl Slot {
    fn identity(&self) -> Option<Identity> {
        match self {
            Slot::Tile(t) => identity(t),
            Slot::Folder(_) => None,
        }
    }

    fn kind(&self) -> ItemKind {
        match self {
            Slot::Tile(t) => ItemKind::of(t),
            Slot::Folder(_) => ItemKind::Folder,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Top {
    Dock,
    Page(usize),
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Loc {
    Dock(usize),
    Tile {
        page: usize,
        idx: usize,
    },
    InFolder {
        top: Top,
        folder: usize,
        page: usize,
        idx: usize,
    },
}

impl Loc {
    /// The index in the container: the dock, the page, or the page of the folder.
    pub(super) fn index(self) -> usize {
        match self {
            Loc::Dock(i) | Loc::Tile { idx: i, .. } | Loc::InFolder { idx: i, .. } => i,
        }
    }
}

pub(super) struct Scratch {
    pub(super) dock: Vec<Slot>,
    pub(super) dock_dirty: bool,
    pub(super) pages: Vec<SPage>,
}

impl Scratch {
    pub(super) fn open(l: &Layout) -> Self {
        Self {
            dock: l
                .dock()
                .iter()
                .cloned()
                .map(|d| Slot::from_tile(d.into_tile()))
                .collect(),
            dock_dirty: false,
            pages: l
                .pages()
                .iter()
                .map(|p| SPage::new(p.clone(), None))
                .collect(),
        }
    }

    pub(super) fn page_index(&self, key: PageKey) -> Option<usize> {
        self.pages.iter().position(|p| p.key == key)
    }

    pub(super) fn page_mut(&mut self, i: usize) -> &mut SPage {
        let p = &mut self.pages[i];
        p.dirty = true;
        p
    }

    pub(super) fn dock_mut(&mut self) -> &mut Vec<Slot> {
        self.dock_dirty = true;
        &mut self.dock
    }

    pub(super) fn slots(&self, top: Top) -> &[Slot] {
        match top {
            Top::Dock => &self.dock,
            Top::Page(p) => &self.pages[p].slots,
        }
    }

    pub(super) fn top_locked(&self, top: Top) -> Option<PageKey> {
        match top {
            Top::Dock => None,
            Top::Page(p) => self.pages[p].locked().then_some(self.pages[p].key),
        }
    }

    pub(super) fn locate(&self, id: &ItemId) -> Option<Loc> {
        let tops = std::iter::once(Top::Dock).chain((0..self.pages.len()).map(Top::Page));
        for top in tops {
            for (i, s) in self.slots(top).iter().enumerate() {
                if s.id() == *id {
                    return Some(match top {
                        Top::Dock => Loc::Dock(i),
                        Top::Page(page) => Loc::Tile { page, idx: i },
                    });
                }
                if let Slot::Folder(f) = s
                    && let Some((page, idx)) = f.position(id)
                {
                    return Some(Loc::InFolder {
                        top,
                        folder: i,
                        page,
                        idx,
                    });
                }
            }
        }
        None
    }

    /// The items on screen with identity `of`, except the item `except`. A change that names an
    /// item applies only when this is empty: with a copy on screen, an anonymous id may name
    /// another copy than the one the change meant.
    pub(super) fn others(&self, of: &Identity, except: &ItemId) -> Vec<Loc> {
        let mut out = Vec::new();
        let tops = std::iter::once(Top::Dock).chain((0..self.pages.len()).map(Top::Page));
        for top in tops {
            for (i, s) in self.slots(top).iter().enumerate() {
                match s {
                    Slot::Tile(t) if t.id() != *except && identity(t).as_ref() == Some(of) => {
                        out.push(match top {
                            Top::Dock => Loc::Dock(i),
                            Top::Page(page) => Loc::Tile { page, idx: i },
                        });
                    }
                    Slot::Folder(f) => {
                        for (page, icons) in f.pages.iter().enumerate() {
                            for (idx, icon) in icons.iter().enumerate() {
                                if icon.id != *except && icon_identity(icon) == *of {
                                    out.push(Loc::InFolder {
                                        top,
                                        folder: i,
                                        page,
                                        idx,
                                    });
                                }
                            }
                        }
                    }
                    Slot::Tile(_) => {}
                }
            }
        }
        out
    }

    /// The icon at `loc` in a folder.
    fn icon_at(&self, loc: Loc) -> Option<&Icon> {
        let Loc::InFolder {
            top,
            folder,
            page,
            idx,
        } = loc
        else {
            return None;
        };
        self.folder(top, folder)?.pages.get(page)?.get(idx)
    }

    fn slot_at(&self, loc: Loc) -> Option<&Slot> {
        match loc {
            Loc::Dock(i) => self.dock.get(i),
            Loc::Tile { page, idx } => self.pages.get(page)?.slots.get(idx),
            Loc::InFolder { .. } => None,
        }
    }

    pub(super) fn kind_at(&self, loc: Loc) -> ItemKind {
        match self.slot_at(loc) {
            Some(s) => s.kind(),
            None => self
                .icon_at(loc)
                .map_or(ItemKind::OtherIcon, ItemKind::of_icon),
        }
    }

    pub(super) fn identity_at(&self, loc: Loc) -> Option<Identity> {
        match self.slot_at(loc) {
            Some(s) => s.identity(),
            None => self.icon_at(loc).map(icon_identity),
        }
    }

    /// The ids of the icons of folder `key`, per page.
    pub(super) fn folder_pages(&self, key: FolderKey) -> Option<Vec<Vec<ItemId>>> {
        let (top, i) = self.find_folder(key)?;
        let f = self.folder(top, i)?;
        Some(
            f.pages
                .iter()
                .map(|p| p.iter().map(|icon| icon.id.clone()).collect())
                .collect(),
        )
    }

    pub(super) fn find_folder(&self, key: FolderKey) -> Option<(Top, usize)> {
        let tops = std::iter::once(Top::Dock).chain((0..self.pages.len()).map(Top::Page));
        for top in tops {
            let hit = self
                .slots(top)
                .iter()
                .position(|s| matches!(s, Slot::Folder(f) if f.key == key));
            if let Some(i) = hit {
                return Some((top, i));
            }
        }
        None
    }

    pub(super) fn folder(&self, top: Top, i: usize) -> Option<&SFolder> {
        match self.slots(top).get(i)? {
            Slot::Folder(f) => Some(f),
            Slot::Tile(_) => None,
        }
    }

    pub(super) fn folder_mut(&mut self, top: Top, i: usize) -> Option<&mut SFolder> {
        let slots = match top {
            Top::Dock => self.dock_mut(),
            Top::Page(p) => &mut self.page_mut(p).slots,
        };
        match slots.get_mut(i)? {
            Slot::Folder(f) => Some(f),
            Slot::Tile(_) => None,
        }
    }

    pub(super) fn container_of(&self, loc: Loc) -> Container {
        match loc {
            Loc::Dock(_) => Container::Dock,
            Loc::Tile { page, .. } => Container::Page(self.pages[page].key),
            Loc::InFolder {
                top, folder, page, ..
            } => Container::Folder {
                key: self
                    .folder(top, folder)
                    .map_or_else(|| unreachable!("a located folder exists"), |f| f.key),
                page: small(page),
            },
        }
    }

    /// The locked page that holds the item at `loc`, if any.
    pub(super) fn lock_of(&self, loc: Loc) -> Option<PageKey> {
        match loc {
            Loc::Dock(_) => None,
            Loc::Tile { page, .. } => self.top_locked(Top::Page(page)),
            Loc::InFolder { top, .. } => self.top_locked(top),
        }
    }

    pub(super) fn held_at(&self, loc: Loc) -> Held {
        match loc {
            Loc::Dock(i) => self.dock[i].held(),
            Loc::Tile { page, idx } => self.pages[page].slots[idx].held(),
            Loc::InFolder { .. } => Held::Icon,
        }
    }

    /// Take the item at `loc` out, with its pin (a move clears the pin, as an edit op does).
    pub(super) fn take(&mut self, loc: Loc, id: &ItemId) -> Option<Slot> {
        match loc {
            Loc::Dock(i) => Some(self.dock_mut().remove(i)),
            Loc::Tile { page, idx } => {
                let p = self.page_mut(page);
                p.pins.remove(id);
                Some(p.slots.remove(idx))
            }
            Loc::InFolder {
                top,
                folder,
                page,
                idx,
            } => {
                if let Top::Page(p) = top {
                    self.page_mut(p).pins.remove(id);
                }
                let f = self.folder_mut(top, folder)?;
                Some(Slot::Tile(Tile::Icon(f.pages.get_mut(page)?.remove(idx))))
            }
        }
    }

    /// Put `slot` at `to`. An index past the end goes to the end. A folder page is never made
    /// up: an icon goes to a page that exists, or to a new page right after the last one, and
    /// the second icon for that page finds it there. `Err` gives the slot back when the target
    /// is gone, cannot hold it, or is a folder page further on.
    pub(super) fn insert(&mut self, slot: Slot, to: Place) -> Result<(), Slot> {
        let index = usize::from(to.index);
        match to.container {
            Container::Dock => {
                if slot.held() == Held::Other {
                    return Err(slot);
                }
                let d = self.dock_mut();
                d.insert(index.min(d.len()), slot);
            }
            Container::Page(key) => {
                let Some(p) = self.page_index(key) else {
                    return Err(slot);
                };
                let page = self.page_mut(p);
                page.slots.insert(index.min(page.slots.len()), slot);
            }
            Container::Folder { key, page } => {
                let Some((top, fi)) = self.find_folder(key) else {
                    return Err(slot);
                };
                let Slot::Tile(Tile::Icon(icon)) = slot else {
                    return Err(slot);
                };
                let Some(f) = self.folder_mut(top, fi) else {
                    return Err(Slot::Tile(Tile::Icon(icon)));
                };
                let at = usize::from(page);
                if at > f.pages.len() {
                    return Err(Slot::Tile(Tile::Icon(icon)));
                }
                if at == f.pages.len() {
                    f.pages.push(vec![icon]);
                } else {
                    let list = &mut f.pages[at];
                    list.insert(index.min(list.len()), icon);
                }
            }
        }
        Ok(())
    }

    /// Drop the folders that hold no icon and that no change puts an icon in. An edit op does the
    /// same when its last icon leaves. It must happen before the items go in: such a folder
    /// would take an index, and every index in a change counts the final tiles only.
    /// A locked page keeps its folders: they are its source.
    pub(super) fn drop_empty_folders(&mut self, keep: &HashSet<FolderKey>) {
        let gone = |s: &Slot| matches!(s, Slot::Folder(f) if f.icon_count() == 0 && !keep.contains(&f.key));
        if self.dock.iter().any(gone) {
            self.dock_mut().retain(|s| !gone(s));
        }
        for i in 0..self.pages.len() {
            if !self.pages[i].locked() && self.pages[i].slots.iter().any(gone) {
                self.page_mut(i).slots.retain(|s| !gone(s));
            }
        }
    }

    /// Shape the pages of every folder after the icons left. An empty page is dropped, unless an
    /// icon is bound for the page it would have: `bound` has the pages, per folder, that an
    /// arriving icon names. The pages then count from 0, and an index in a change is a page of
    /// the target (see `diff`).
    pub(super) fn compact_folders(&mut self, bound: &HashMap<FolderKey, HashSet<usize>>) {
        for s in &mut self.dock {
            if let Slot::Folder(f) = s {
                f.compact(bound.get(&f.key));
            }
        }
        for p in self.pages.iter_mut().filter(|p| !p.locked()) {
            for s in &mut p.slots {
                if let Slot::Folder(f) = s {
                    f.compact(bound.get(&f.key));
                }
            }
        }
    }
}
