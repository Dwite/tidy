//! Pure edit ops on a [`Layout`] (O§12).
//!
//! Every op takes `&Layout` and returns a new `Layout`, or an [`EditError`]. The old value is
//! never touched, so undo is a stack of layouts (see `History`). An op clones the page vector
//! (pointer copies) and calls `Arc::make_mut` on the pages it changes, so an edit copies only
//! those pages. The result always goes through [`Layout::new`]: a layout an op returns meets every
//! limit.
//!
//! Rules that hold for all ops:
//!
//! - A read-only layout refuses every edit ([`EditError::ReadOnly`]).
//! - A locked page refuses every edit that reads from it or writes to it
//!   ([`EditError::Locked`]). Pages added or removed around it do not change it.
//! - A page, a folder page or a folder that loses its last tile is removed. An unlocked page
//!   exists only while it holds a tile, so a new page comes only from a drop
//!   (`move_to_new_page`). A locked page stays even with no tile: it holds raw items.
//! - Every op returns through [`Layout::new`], an op that changes nothing included.
//! - Moving a tile clears its pin. A pin fixes a cell, so a pinned tile cannot move by order.
//! - Index arguments are positions in the container after the moved tile has left its old place
//!   and any folder it emptied is gone. They are not positions in the layout before the edit.
//! - The App Library is not part of the layout. `to_library` hands the removed icon to the
//!   caller, and `from_library` takes an icon from the caller. Whether an app is installed is a
//!   later check (O§4).
//! - Fresh page and folder keys come from the caller's [`KeyAlloc`], the one `decode` uses. An op
//!   first reserves every key of the source layout, so a new page never takes the key of a
//!   page the same op removed.

use std::sync::Arc;

use crate::id::{Cell, FolderKey, ItemId, KeyAlloc, PageKey};
use crate::item::{DockTile, Folder, FolderName, FolderPage, Icon, Tile};
use crate::layout::{Grid, Layout, LayoutError, Page, Pins, ReadOnly};
use crate::nonempty::NonEmptyVec;

/// Where a tile lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Container {
    Dock,
    Page(PageKey),
    /// One page of a folder. `page` equal to the folder's page count means "a new last page".
    Folder {
        key: FolderKey,
        page: u8,
    },
}

/// A position in a container.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    pub container: Container,
    pub index: u8,
}

/// The kind of a container, for error messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerKind {
    Dock,
    Page,
    Folder,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    #[error("the layout is view-only: {0:?}")]
    ReadOnly(ReadOnly),
    #[error("no such item: {0:?}")]
    NoSuchItem(ItemId),
    #[error("no such page {}", .0.get())]
    NoSuchPage(PageKey),
    #[error("no such folder {}", .0.get())]
    NoSuchFolder(FolderKey),
    #[error("folder {} has no page {page}", .folder.get())]
    NoSuchFolderPage { folder: FolderKey, page: u8 },
    #[error("page {} is locked and cannot be edited", .0.get())]
    Locked(PageKey),
    #[error("index {index} is out of range, the container allows 0 to {max}")]
    IndexOutOfRange { index: usize, max: usize },
    #[error("{item:?} cannot go in a {container:?}")]
    CannotHold {
        item: ItemId,
        container: ContainerKind,
    },
    /// Only apps and offloaded apps go to the App Library and come back (P10, C2).
    #[error("{0:?} is not an app")]
    NotAnApp(ItemId),
    #[error("{0:?} cannot make a folder: both items must be icons, the target not in a folder")]
    CannotMakeFolder(ItemId),
    #[error("cannot make a folder of an item and itself")]
    SameItem(ItemId),
    #[error("{0:?} is not a tile of a page")]
    NotOnPage(ItemId),
    #[error("{0:?} cannot be pinned")]
    NotPinnable(ItemId),
    #[error("{0:?} is not pinned")]
    NotPinned(ItemId),
    /// The edit would break a limit (see [`Layout::new`]).
    #[error("the edit breaks a limit: {0}")]
    Invalid(#[from] LayoutError),
}

/// Container of a tile list: the dock, or the page at this index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Top {
    Dock,
    Page(usize),
}

/// Where an item sits, by index.
#[derive(Clone, Copy, Debug)]
enum Loc {
    Dock(usize),
    Tile {
        page: usize,
        tile: usize,
    },
    InFolder {
        top: Top,
        folder: usize,
        fpage: usize,
        icon: usize,
    },
}

impl Loc {
    fn page(self) -> Option<usize> {
        match self {
            Loc::Dock(_) | Loc::InFolder { top: Top::Dock, .. } => None,
            Loc::Tile { page, .. }
            | Loc::InFolder {
                top: Top::Page(page),
                ..
            } => Some(page),
        }
    }
}

/// A scratch copy of a layout. Cloning it is pointer copies, so a failed edit costs nothing.
struct Work {
    grid: Arc<Grid>,
    dock: Arc<Vec<DockTile>>,
    pages: Vec<Arc<Page>>,
}

impl Work {
    fn open(l: &Layout) -> Result<Self, EditError> {
        if let Some(r) = l.read_only() {
            return Err(EditError::ReadOnly(r.clone()));
        }
        Ok(Self {
            grid: l.grid().clone(),
            dock: l.dock_arc().clone(),
            pages: l.pages().to_vec(),
        })
    }

    fn finish(self) -> Result<Layout, EditError> {
        Layout::new(self.grid, self.dock, self.pages).map_err(EditError::Invalid)
    }

    fn reserve(&self, keys: &mut KeyAlloc) {
        for p in &self.pages {
            keys.reserve_page(p.key());
            for t in p.tiles() {
                if let Tile::Folder(f) = t {
                    keys.reserve_folder(f.key());
                }
            }
        }
        for t in self.dock.iter() {
            if let DockTile::Folder(f) = t {
                keys.reserve_folder(f.key());
            }
        }
    }

    fn find(&self, id: &ItemId) -> Option<Loc> {
        let in_folder = |f: &Folder| {
            f.pages.iter().enumerate().find_map(|(fpage, p)| {
                p.icons()
                    .position(|i| i.id == *id)
                    .map(|icon| (fpage, icon))
            })
        };
        for (i, t) in self.dock.iter().enumerate() {
            match t {
                DockTile::Icon(x) if x.id == *id => return Some(Loc::Dock(i)),
                DockTile::Folder(f) if f.id() == *id => return Some(Loc::Dock(i)),
                DockTile::Folder(f) => {
                    if let Some((fpage, icon)) = in_folder(f) {
                        return Some(Loc::InFolder {
                            top: Top::Dock,
                            folder: i,
                            fpage,
                            icon,
                        });
                    }
                }
                DockTile::Icon(_) => {}
            }
        }
        for (page, p) in self.pages.iter().enumerate() {
            for (tile, t) in p.tiles().iter().enumerate() {
                if t.id() == *id {
                    return Some(Loc::Tile { page, tile });
                }
                if let Tile::Folder(f) = t
                    && let Some((fpage, icon)) = in_folder(f)
                {
                    return Some(Loc::InFolder {
                        top: Top::Page(page),
                        folder: tile,
                        fpage,
                        icon,
                    });
                }
            }
        }
        None
    }

    fn find_folder(&self, key: FolderKey) -> Option<(Top, usize)> {
        let hit = self.dock.iter().position(|t| t.id() == ItemId::Folder(key));
        if let Some(i) = hit {
            return Some((Top::Dock, i));
        }
        self.pages.iter().enumerate().find_map(|(p, page)| {
            page.tiles()
                .iter()
                .position(|t| t.id() == ItemId::Folder(key))
                .map(|i| (Top::Page(p), i))
        })
    }

    fn page_index(&self, key: PageKey) -> Result<usize, EditError> {
        self.pages
            .iter()
            .position(|p| p.key() == key)
            .ok_or(EditError::NoSuchPage(key))
    }

    fn check_unlocked(&self, page: Option<usize>) -> Result<(), EditError> {
        match page.map(|i| &self.pages[i]) {
            Some(p) if p.lock().is_some() => Err(EditError::Locked(p.key())),
            _ => Ok(()),
        }
    }

    fn page_mut(&mut self, i: usize) -> &mut Page {
        Arc::make_mut(&mut self.pages[i])
    }

    fn folder_mut(&mut self, top: Top, idx: usize) -> Option<&mut Folder> {
        match top {
            Top::Dock => match Arc::make_mut(&mut self.dock).get_mut(idx)? {
                DockTile::Folder(f) => Some(f),
                DockTile::Icon(_) => None,
            },
            Top::Page(p) => match self.page_mut(p).tiles.get_mut(idx)? {
                Tile::Folder(f) => Some(f),
                _ => None,
            },
        }
    }

    /// The icon at `loc`, if it is one.
    fn icon_at(&self, loc: Loc) -> Option<&Icon> {
        match loc {
            Loc::Dock(i) => match self.dock.get(i)? {
                DockTile::Icon(x) => Some(x),
                DockTile::Folder(_) => None,
            },
            Loc::Tile { page, tile } => match self.pages[page].tiles().get(tile)? {
                Tile::Icon(x) => Some(x),
                _ => None,
            },
            Loc::InFolder {
                top,
                folder,
                fpage,
                icon,
            } => {
                let f = match top {
                    Top::Dock => match self.dock.get(folder)? {
                        DockTile::Folder(f) => f,
                        DockTile::Icon(_) => return None,
                    },
                    Top::Page(p) => match self.pages[p].tiles().get(folder)? {
                        Tile::Folder(f) => f,
                        _ => return None,
                    },
                };
                f.pages.get(fpage)?.0.as_slice().get(icon)
            }
        }
    }

    /// Remove the item at `loc`, and its pin. A folder page or folder that loses its last icon
    /// goes with it. An emptied page stays until [`Layout::new`] drops it.
    fn take(&mut self, loc: Loc, id: &ItemId) -> Option<Tile> {
        match loc {
            Loc::Dock(i) => {
                let d = Arc::make_mut(&mut self.dock);
                (i < d.len()).then(|| d.remove(i).into_tile())
            }
            Loc::Tile { page, tile } => {
                let p = self.page_mut(page);
                p.pins.remove(id);
                (tile < p.tiles.len()).then(|| p.tiles.remove(tile))
            }
            Loc::InFolder {
                top,
                folder,
                fpage,
                icon,
            } => {
                if let Top::Page(p) = top {
                    self.page_mut(p).pins.remove(id);
                }
                let f = self.folder_mut(top, folder)?;
                let taken = if let Some(i) = f.pages.get_mut(fpage)?.0.remove(icon) {
                    i
                } else {
                    // The only icon on its folder page: the page goes, and the folder with it
                    // when it was the last page.
                    let only = f.pages.remove(fpage).0.into_vec().into_iter().next()?;
                    if f.pages.is_empty() {
                        self.remove_at(top, folder);
                    }
                    only
                };
                Some(Tile::Icon(taken))
            }
        }
    }

    fn remove_at(&mut self, top: Top, idx: usize) {
        match top {
            Top::Dock => {
                Arc::make_mut(&mut self.dock).remove(idx);
            }
            Top::Page(p) => {
                self.page_mut(p).tiles.remove(idx);
            }
        }
    }

    fn drop_empty_pages(&mut self) {
        self.pages.retain(|p| !p.is_empty());
    }

    /// Put `tile` at `to`. Refuses what the container cannot hold. `Layout::new` checks the rest.
    fn insert(&mut self, tile: Tile, to: Place) -> Result<(), EditError> {
        let index = usize::from(to.index);
        let cannot = |t: &Tile, container| EditError::CannotHold {
            item: t.id(),
            container,
        };
        match to.container {
            Container::Dock => {
                let tile = tile
                    .into_dock()
                    .map_err(|t| cannot(&t, ContainerKind::Dock))?;
                let d = Arc::make_mut(&mut self.dock);
                if index > d.len() {
                    return Err(EditError::IndexOutOfRange {
                        index,
                        max: d.len(),
                    });
                }
                d.insert(index, tile);
            }
            Container::Page(key) => {
                let p = self.page_index(key)?;
                self.check_unlocked(Some(p))?;
                let page = self.page_mut(p);
                if index > page.tiles.len() {
                    return Err(EditError::IndexOutOfRange {
                        index,
                        max: page.tiles.len(),
                    });
                }
                page.tiles.insert(index, tile);
            }
            Container::Folder { key, page } => {
                let (top, fi) = self.find_folder(key).ok_or(EditError::NoSuchFolder(key))?;
                self.check_unlocked(match top {
                    Top::Dock => None,
                    Top::Page(p) => Some(p),
                })?;
                let Tile::Icon(icon) = tile else {
                    return Err(cannot(&tile, ContainerKind::Folder));
                };
                let f = self
                    .folder_mut(top, fi)
                    .ok_or(EditError::NoSuchFolder(key))?;
                let fpage = usize::from(page);
                if let Some(fp) = f.pages.get_mut(fpage) {
                    let max = fp.len();
                    fp.0.insert(index, icon)
                        .map_err(|_| EditError::IndexOutOfRange { index, max })?;
                } else if fpage == f.pages.len() && index == 0 {
                    f.pages.extend(NonEmptyVec::new(vec![icon]).map(FolderPage));
                } else {
                    return Err(EditError::NoSuchFolderPage { folder: key, page });
                }
            }
        }
        Ok(())
    }

    /// Insert a one-tile page at `index` (counted after empty pages are gone). Call
    /// [`Work::reserve`] before anything leaves the layout, so no key of the source is reused.
    fn insert_page(&mut self, tile: Tile, index: u8, keys: &mut KeyAlloc) -> Result<(), EditError> {
        self.drop_empty_pages();
        let index = usize::from(index);
        if index > self.pages.len() {
            return Err(EditError::IndexOutOfRange {
                index,
                max: self.pages.len(),
            });
        }
        let page = Page::new(keys.page(), vec![tile], Pins::default());
        self.pages.insert(index, Arc::new(page));
        Ok(())
    }
}

impl Layout {
    /// Move an item to `to`: within a container, or between dock, pages and folders.
    ///
    /// Moving a folder's only icon inside its own folder changes nothing. Its only place there
    /// is page 0, index 0: once the icon has left, the folder has no page.
    pub fn move_item(&self, item: &ItemId, to: Place) -> Result<Layout, EditError> {
        let mut w = Work::open(self)?;
        let loc = w
            .find(item)
            .ok_or_else(|| EditError::NoSuchItem(item.clone()))?;
        w.check_unlocked(loc.page())?;
        if let (Loc::InFolder { top, folder, .. }, Container::Folder { key, page }) =
            (loc, to.container)
            && w.find_folder(key) == Some((top, folder))
            && w.folder_icon_count(top, folder) == Some(1)
        {
            if page != 0 {
                return Err(EditError::NoSuchFolderPage { folder: key, page });
            }
            if to.index != 0 {
                return Err(EditError::IndexOutOfRange {
                    index: usize::from(to.index),
                    max: 0,
                });
            }
            return w.finish();
        }
        let tile = w
            .take(loc, item)
            .ok_or_else(|| EditError::NoSuchItem(item.clone()))?;
        w.insert(tile, to)?;
        w.finish()
    }

    /// Move an item to a new page of its own, at page position `index`.
    ///
    /// This is the drop target past the last page, or between pages. `index` counts pages after
    /// the item left its old page, so a one-tile page that is emptied does not count.
    pub fn move_to_new_page(
        &self,
        item: &ItemId,
        index: u8,
        keys: &mut KeyAlloc,
    ) -> Result<Layout, EditError> {
        let mut w = Work::open(self)?;
        let loc = w
            .find(item)
            .ok_or_else(|| EditError::NoSuchItem(item.clone()))?;
        w.check_unlocked(loc.page())?;
        w.reserve(keys);
        let tile = w
            .take(loc, item)
            .ok_or_else(|| EditError::NoSuchItem(item.clone()))?;
        w.insert_page(tile, index, keys)?;
        w.finish()
    }

    /// Take an app off the screen. Returns the layout and the icon, as data for the caller.
    ///
    /// Only apps and offloaded apps may leave (P10, C2). Web clips, web apps and unknown items stay.
    pub fn to_library(&self, item: &ItemId) -> Result<(Layout, Icon), EditError> {
        let mut w = Work::open(self)?;
        let loc = w
            .find(item)
            .ok_or_else(|| EditError::NoSuchItem(item.clone()))?;
        w.check_unlocked(loc.page())?;
        if !w.icon_at(loc).is_some_and(Icon::is_library_app) {
            return Err(EditError::NotAnApp(item.clone()));
        }
        let Some(Tile::Icon(icon)) = w.take(loc, item) else {
            return Err(EditError::NotAnApp(item.clone()));
        };
        Ok((w.finish()?, icon))
    }

    /// Put an app from the App Library at `to`. The icon must be an app or offloaded app that
    /// is not on screen.
    pub fn from_library(&self, icon: Icon, to: Place) -> Result<Layout, EditError> {
        let mut w = Work::open(self)?;
        if !icon.is_library_app() {
            return Err(EditError::NotAnApp(icon.id));
        }
        w.insert(Tile::Icon(icon), to)?;
        w.finish()
    }

    /// Put an app from the App Library on a new page of its own, at page position `index`.
    pub fn from_library_to_new_page(
        &self,
        icon: Icon,
        index: u8,
        keys: &mut KeyAlloc,
    ) -> Result<Layout, EditError> {
        let mut w = Work::open(self)?;
        if !icon.is_library_app() {
            return Err(EditError::NotAnApp(icon.id));
        }
        w.reserve(keys);
        w.insert_page(Tile::Icon(icon), index, keys)?;
        w.finish()
    }

    /// Drop `dragged` onto `onto`: both go into a new folder called `name`, at the place of
    /// `onto`, `onto` first. `onto` must be an icon on a page or in the dock. `dragged` must be an
    /// icon anywhere, a folder child included.
    pub fn create_folder(
        &self,
        dragged: &ItemId,
        onto: &ItemId,
        name: &str,
        keys: &mut KeyAlloc,
    ) -> Result<Layout, EditError> {
        if dragged == onto {
            return Err(EditError::SameItem(dragged.clone()));
        }
        let mut w = Work::open(self)?;
        let a = w
            .find(dragged)
            .ok_or_else(|| EditError::NoSuchItem(dragged.clone()))?;
        let b = w
            .find(onto)
            .ok_or_else(|| EditError::NoSuchItem(onto.clone()))?;
        w.check_unlocked(a.page())?;
        w.check_unlocked(b.page())?;
        if w.icon_at(a).is_none() {
            return Err(EditError::CannotMakeFolder(dragged.clone()));
        }
        if matches!(b, Loc::InFolder { .. }) || w.icon_at(b).is_none() {
            return Err(EditError::CannotMakeFolder(onto.clone()));
        }
        w.reserve(keys);
        let Some(Tile::Icon(dragged_icon)) = w.take(a, dragged) else {
            return Err(EditError::CannotMakeFolder(dragged.clone()));
        };
        // Taking `dragged` can shift `onto`: it may leave a folder that then disappears.
        let b = w
            .find(onto)
            .ok_or_else(|| EditError::NoSuchItem(onto.clone()))?;
        let Some(Tile::Icon(onto_icon)) = w.take(b, onto) else {
            return Err(EditError::CannotMakeFolder(onto.clone()));
        };
        let folder = Folder::created(keys.folder(), name, onto_icon, dragged_icon);
        match b {
            Loc::Dock(i) => Arc::make_mut(&mut w.dock).insert(i, DockTile::Folder(folder)),
            Loc::Tile { page, tile } => w.page_mut(page).tiles.insert(tile, Tile::Folder(folder)),
            Loc::InFolder { .. } => return Err(EditError::CannotMakeFolder(onto.clone())),
        }
        w.finish()
    }

    /// Give a folder a custom name.
    pub fn rename_folder(&self, key: FolderKey, name: &str) -> Result<Layout, EditError> {
        let mut w = Work::open(self)?;
        let (top, i) = w.find_folder(key).ok_or(EditError::NoSuchFolder(key))?;
        w.check_unlocked(top_page(top))?;
        let f = w.folder_mut(top, i).ok_or(EditError::NoSuchFolder(key))?;
        f.name = FolderName::Custom(Arc::from(name));
        w.finish()
    }

    /// Replace a folder by its icons, in order, at the folder's place. The container must have
    /// room for them, or the edit fails with [`EditError::Invalid`].
    pub fn dissolve_folder(&self, key: FolderKey) -> Result<Layout, EditError> {
        let mut w = Work::open(self)?;
        let (top, i) = w.find_folder(key).ok_or(EditError::NoSuchFolder(key))?;
        w.check_unlocked(top_page(top))?;
        match top {
            Top::Dock => {
                let d = Arc::make_mut(&mut w.dock);
                let DockTile::Folder(f) = d.remove(i) else {
                    return Err(EditError::NoSuchFolder(key));
                };
                d.splice(i..i, f.icons().cloned().map(DockTile::Icon));
            }
            Top::Page(p) => {
                let page = w.page_mut(p);
                let Tile::Folder(f) = page.tiles.remove(i) else {
                    return Err(EditError::NoSuchFolder(key));
                };
                page.tiles.splice(i..i, f.icons().cloned().map(Tile::Icon));
            }
        }
        w.finish()
    }

    /// Pin a tile of a page to `cell` (spec §6). Data only: the pin ledger is a later PR.
    /// An earlier pin of the same tile is replaced.
    pub fn pin(&self, item: &ItemId, cell: Cell) -> Result<Layout, EditError> {
        let mut w = Work::open(self)?;
        let Some(Loc::Tile { page, tile }) = w.find(item) else {
            return Err(EditError::NotOnPage(item.clone()));
        };
        w.check_unlocked(Some(page))?;
        if !w.pages[page].tiles()[tile].is_pinnable() {
            return Err(EditError::NotPinnable(item.clone()));
        }
        w.page_mut(page).pins.set(item.clone(), cell);
        w.finish()
    }

    /// Remove the pin of a tile.
    pub fn unpin(&self, item: &ItemId) -> Result<Layout, EditError> {
        let mut w = Work::open(self)?;
        let Some(Loc::Tile { page, .. }) = w.find(item) else {
            return Err(EditError::NotOnPage(item.clone()));
        };
        w.check_unlocked(Some(page))?;
        if !w.page_mut(page).pins.remove(item) {
            return Err(EditError::NotPinned(item.clone()));
        }
        w.finish()
    }
}

fn top_page(top: Top) -> Option<usize> {
    match top {
        Top::Dock => None,
        Top::Page(p) => Some(p),
    }
}

impl Work {
    /// Icons in one folder, over all its pages.
    fn folder_icon_count(&self, top: Top, folder: usize) -> Option<usize> {
        let f = match top {
            Top::Dock => match self.dock.get(folder)? {
                DockTile::Folder(f) => f,
                DockTile::Icon(_) => return None,
            },
            Top::Page(p) => match self.pages[p].tiles().get(folder)? {
                Tile::Folder(f) => f,
                _ => return None,
            },
        };
        Some(f.icons().count())
    }
}

#[cfg(test)]
#[allow(clippy::many_single_char_names)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::item::WidgetSize::{Large, Medium, Small};
    use crate::layout::PageLock;
    use crate::testkit::{
        app, apps_page, dock, folder, icon, id, layout, locked, offloaded, page, unknown, web_clip,
        wid,
    };

    fn num(id: &ItemId) -> String {
        match id {
            ItemId::Display(d) => d.as_str().trim_start_matches("com.example.app").to_owned(),
            ItemId::Folder(k) => format!("f{}", k.get()),
            ItemId::Anon(_) => "?".to_owned(),
        }
    }

    fn folder_text(f: &Folder) -> String {
        let pages: Vec<String> = f
            .pages()
            .iter()
            .map(|p| p.icons().map(|i| num(i.id())).collect::<Vec<_>>().join(" "))
            .collect();
        format!("F{}({})", f.key().get(), pages.join("/"))
    }

    /// `dock[1 2] p[3 4 F1(5 6/7)] p[8]`
    fn show(l: &Layout) -> String {
        let dock: Vec<String> = l
            .dock()
            .iter()
            .map(|t| match t {
                DockTile::Icon(i) => num(i.id()),
                DockTile::Folder(f) => folder_text(f),
            })
            .collect();
        let mut out = format!("dock[{}]", dock.join(" "));
        for p in l.pages() {
            let tiles: Vec<String> = p
                .tiles()
                .iter()
                .map(|t| match t {
                    Tile::Folder(f) => folder_text(f),
                    other => num(&other.id()),
                })
                .collect();
            let _ = write!(out, " p[{}]", tiles.join(" "));
        }
        out
    }

    fn at(container: Container, index: u8) -> Place {
        Place { container, index }
    }

    fn page_at(l: &Layout, i: usize) -> Container {
        Container::Page(l.pages()[i].key())
    }

    fn two_pages() -> (Layout, KeyAlloc) {
        let mut k = KeyAlloc::new();
        let l = layout(
            dock(&[90, 91]),
            vec![
                page(&mut k, vec![icon(1), icon(2), icon(3)]),
                page(&mut k, vec![icon(4), icon(5)]),
            ],
        );
        (l, k)
    }

    #[test]
    fn move_within_a_page_reorders() {
        let (l, _) = two_pages();
        let out = l.move_item(&id(1), at(page_at(&l, 0), 2)).unwrap();
        assert_eq!(show(&out), "dock[90 91] p[2 3 1] p[4 5]");
        let out = l.move_item(&id(3), at(page_at(&l, 0), 0)).unwrap();
        assert_eq!(show(&out), "dock[90 91] p[3 1 2] p[4 5]");
    }

    #[test]
    fn move_between_pages() {
        let (l, _) = two_pages();
        let out = l.move_item(&id(2), at(page_at(&l, 1), 1)).unwrap();
        assert_eq!(show(&out), "dock[90 91] p[1 3] p[4 2 5]");
    }

    #[test]
    fn an_edit_copies_only_the_pages_it_changes() {
        let mut k = KeyAlloc::new();
        let l = layout(
            vec![],
            (0..15).map(|i| apps_page(&mut k, i * 10, 5)).collect(),
        );
        let out = l.move_item(&id(0), at(page_at(&l, 3), 0)).unwrap();
        let copied: Vec<usize> = (0..15)
            .filter(|i| !Arc::ptr_eq(&l.pages()[*i], &out.pages()[*i]))
            .collect();
        assert_eq!(copied, vec![0, 3]);
        assert!(Arc::ptr_eq(l.dock_arc(), out.dock_arc()));
        // The source layout is untouched.
        assert_eq!(l.pages()[0].tiles().len(), 5);
    }

    #[test]
    fn a_page_goes_when_its_last_tile_leaves() {
        let (l, _) = two_pages();
        let a = l.move_item(&id(4), at(page_at(&l, 0), 0)).unwrap();
        let b = a.move_item(&id(5), at(page_at(&a, 0), 0)).unwrap();
        assert_eq!(show(&b), "dock[90 91] p[5 4 1 2 3]");
        assert_eq!(b.pages().len(), 1);
    }

    #[test]
    fn moving_the_only_tile_inside_its_own_page_keeps_the_page() {
        let mut k = KeyAlloc::new();
        let l = layout(vec![], vec![page(&mut k, vec![icon(1)])]);
        let out = l.move_item(&id(1), at(page_at(&l, 0), 0)).unwrap();
        assert_eq!(out, l);
    }

    #[test]
    fn move_to_and_from_the_dock() {
        let (l, _) = two_pages();
        let out = l.move_item(&id(1), at(Container::Dock, 1)).unwrap();
        assert_eq!(show(&out), "dock[90 1 91] p[2 3] p[4 5]");
        let back = out.move_item(&id(90), at(page_at(&out, 1), 2)).unwrap();
        assert_eq!(show(&back), "dock[1 91] p[2 3] p[4 5 90]");
    }

    #[test]
    fn dock_limits_and_types() {
        let mut k = KeyAlloc::new();
        let l = layout(
            dock(&[90, 91, 92, 93]),
            vec![page(&mut k, vec![icon(1), wid(Small, 2)])],
        );
        assert_eq!(
            l.move_item(&id(1), at(Container::Dock, 0)),
            Err(EditError::Invalid(LayoutError::DockOverCapacity {
                found: 5,
                max: 4
            }))
        );
        let l2 = layout(dock(&[90]), l.pages().to_vec());
        assert_eq!(
            l2.move_item(&id(2), at(Container::Dock, 0)),
            Err(EditError::CannotHold {
                item: id(2),
                container: ContainerKind::Dock
            })
        );
        assert!(l2.move_item(&id(1), at(Container::Dock, 1)).is_ok());
    }

    #[test]
    fn index_out_of_range() {
        let (l, _) = two_pages();
        assert_eq!(
            l.move_item(&id(1), at(page_at(&l, 1), 3)),
            Err(EditError::IndexOutOfRange { index: 3, max: 2 })
        );
        assert_eq!(
            l.move_item(&id(1), at(page_at(&l, 0), 3)),
            Err(EditError::IndexOutOfRange { index: 3, max: 2 })
        );
        assert!(l.move_item(&id(1), at(page_at(&l, 0), 2)).is_ok());
    }

    #[test]
    fn missing_things() {
        let (l, _) = two_pages();
        assert_eq!(
            l.move_item(&id(77), at(Container::Dock, 0)),
            Err(EditError::NoSuchItem(id(77)))
        );
        let mut k = KeyAlloc::new();
        let _ = (k.page(), k.page());
        let ghost = Container::Page(k.page());
        assert!(matches!(
            l.move_item(&id(1), at(ghost, 0)),
            Err(EditError::NoSuchPage(_))
        ));
        let _ = (k.folder(), k.folder());
        let fk = k.folder();
        assert_eq!(
            l.move_item(&id(1), at(Container::Folder { key: fk, page: 0 }, 0)),
            Err(EditError::NoSuchFolder(fk))
        );
    }

    fn with_folder() -> (Layout, FolderKey) {
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[10, 11], &[12]]);
        let key = f.key();
        let l = layout(
            dock(&[90]),
            vec![
                page(&mut k, vec![icon(1), Tile::Folder(f), icon(2)]),
                page(&mut k, vec![icon(3)]),
            ],
        );
        (l, key)
    }

    #[test]
    fn move_into_and_out_of_a_folder() {
        let (l, key) = with_folder();
        let inside = l
            .move_item(&id(1), at(Container::Folder { key, page: 0 }, 1))
            .unwrap();
        assert_eq!(show(&inside), "dock[90] p[F1(10 1 11/12) 2] p[3]");
        let out = inside
            .move_item(&id(11), at(page_at(&inside, 1), 0))
            .unwrap();
        assert_eq!(show(&out), "dock[90] p[F1(10 1/12) 2] p[11 3]");
    }

    #[test]
    fn move_between_pages_of_a_folder_and_to_a_new_folder_page() {
        let (l, key) = with_folder();
        let a = l
            .move_item(&id(10), at(Container::Folder { key, page: 1 }, 0))
            .unwrap();
        assert_eq!(show(&a), "dock[90] p[1 F1(11/10 12) 2] p[3]");
        let b = l
            .move_item(&id(10), at(Container::Folder { key, page: 2 }, 0))
            .unwrap();
        assert_eq!(show(&b), "dock[90] p[1 F1(11/12/10) 2] p[3]");
        assert_eq!(
            l.move_item(&id(10), at(Container::Folder { key, page: 3 }, 0)),
            Err(EditError::NoSuchFolderPage {
                folder: key,
                page: 3
            })
        );
        assert_eq!(
            l.move_item(&id(10), at(Container::Folder { key, page: 2 }, 1)),
            Err(EditError::NoSuchFolderPage {
                folder: key,
                page: 2
            })
        );
    }

    #[test]
    fn a_folder_page_goes_when_its_last_icon_leaves_and_the_folder_with_it() {
        let (l, key) = with_folder();
        let a = l.move_item(&id(12), at(page_at(&l, 1), 0)).unwrap();
        assert_eq!(show(&a), "dock[90] p[1 F1(10 11) 2] p[12 3]");
        let b = a.move_item(&id(10), at(page_at(&a, 1), 0)).unwrap();
        let c = b.move_item(&id(11), at(page_at(&b, 1), 0)).unwrap();
        assert_eq!(show(&c), "dock[90] p[1 2] p[11 10 12 3]");
        assert_eq!(c.dock().len(), 1);
        let _ = key;
    }

    #[test]
    fn an_emptied_folder_does_not_shift_the_drop_index() {
        // The folder sits at index 1 of the page. Its last icon is dropped at index 2 of that
        // page. Index 2 counts the page without the folder: [1 2] -> [1 2 x].
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[10]]);
        let l = layout(
            vec![],
            vec![page(&mut k, vec![icon(1), Tile::Folder(f), icon(2)])],
        );
        let out = l.move_item(&id(10), at(page_at(&l, 0), 2)).unwrap();
        assert_eq!(show(&out), "dock[] p[1 2 10]");
    }

    #[test]
    fn moving_the_only_icon_of_a_folder_inside_it_changes_nothing() {
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[10]]);
        let key = f.key();
        let l = layout(vec![], vec![page(&mut k, vec![Tile::Folder(f)])]);
        let out = l
            .move_item(&id(10), at(Container::Folder { key, page: 0 }, 0))
            .unwrap();
        assert_eq!(out, l);
    }

    #[test]
    fn moving_the_only_icon_of_a_folder_checks_the_destination() {
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[10]]);
        let key = f.key();
        let l = layout(vec![], vec![page(&mut k, vec![Tile::Folder(f)])]);
        let to = |page, index| at(Container::Folder { key, page }, index);
        assert_eq!(
            l.move_item(&id(10), to(255, 255)),
            Err(EditError::NoSuchFolderPage {
                folder: key,
                page: 255
            })
        );
        assert_eq!(
            l.move_item(&id(10), to(0, 3)),
            Err(EditError::IndexOutOfRange { index: 3, max: 0 })
        );
    }

    #[test]
    fn a_move_that_changes_nothing_still_goes_through_the_checked_constructor() {
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[10]]);
        let key = f.key();
        let mut empty = folder(&mut k, &[&[11]]);
        let empty_key = empty.key();
        empty.pages.clear();
        // Only decode can build a layout that breaks a limit on an unlocked page.
        let l = Layout::from_decoded(
            Arc::new(Grid::default()),
            Arc::new(vec![]),
            vec![
                page(&mut k, vec![Tile::Folder(f)]),
                page(&mut k, vec![icon(1), Tile::Folder(empty)]),
            ],
            None,
        );
        assert_eq!(
            l.move_item(&id(10), at(Container::Folder { key, page: 0 }, 0)),
            Err(EditError::Invalid(LayoutError::EmptyFolder(empty_key)))
        );
    }

    #[test]
    fn folders_and_widgets_cannot_go_in_a_folder() {
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[10]]);
        let g = folder(&mut k, &[&[20]]);
        let (fk, gid) = (f.key(), g.id());
        let l = layout(
            vec![],
            vec![page(
                &mut k,
                vec![Tile::Folder(f), Tile::Folder(g), wid(Small, 5)],
            )],
        );
        let to = at(Container::Folder { key: fk, page: 0 }, 0);
        assert_eq!(
            l.move_item(&gid, to),
            Err(EditError::CannotHold {
                item: gid,
                container: ContainerKind::Folder
            })
        );
        assert!(matches!(
            l.move_item(&id(5), to),
            Err(EditError::CannotHold { .. })
        ));
    }

    #[test]
    fn a_full_folder_page_refuses_another_icon() {
        let mut k = KeyAlloc::new();
        let nine: Vec<u32> = (10..19).collect();
        let f = folder(&mut k, &[&nine]);
        let key = f.key();
        let l = layout(vec![], vec![page(&mut k, vec![icon(1), Tile::Folder(f)])]);
        assert!(matches!(
            l.move_item(&id(1), at(Container::Folder { key, page: 0 }, 0)),
            Err(EditError::Invalid(LayoutError::FolderPageOverCapacity {
                found: 10,
                max: 9,
                ..
            }))
        ));
        // A new folder page takes it.
        assert!(
            l.move_item(&id(1), at(Container::Folder { key, page: 1 }, 0))
                .is_ok()
        );
    }

    #[test]
    fn a_dock_folder_takes_part() {
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[10]]);
        let key = f.key();
        let l = layout(vec![DockTile::Folder(f)], vec![page(&mut k, vec![icon(1)])]);
        let a = l
            .move_item(&id(1), at(Container::Folder { key, page: 0 }, 1))
            .unwrap();
        assert_eq!(show(&a), "dock[F1(10 1)]");
        let b = a.move_item(&id(10), at(Container::Dock, 1)).unwrap();
        assert_eq!(show(&b), "dock[F1(1) 10]");
    }

    fn locked_layout() -> Layout {
        let mut k = KeyAlloc::new();
        let weird = locked(
            &page(&mut k, vec![icon(50), icon(51)]),
            PageLock::DoesNotFitModel,
        );
        let sized = locked(
            &page(&mut k, vec![icon(60)]),
            PageLock::UnknownFootprint(id(60)),
        );
        layout(
            dock(&[90]),
            vec![
                page(&mut k, vec![icon(1), icon(2)]),
                weird,
                sized,
                page(&mut k, vec![icon(3)]),
            ],
        )
    }

    #[test]
    fn locked_pages_refuse_every_op() {
        let l = locked_layout();
        let lk = l.pages()[1].key();
        let open = page_at(&l, 0);
        let on_locked = page_at(&l, 1);
        let mut keys = KeyAlloc::new();
        let mut keys2 = KeyAlloc::new();
        // Out of a locked page.
        assert_eq!(
            l.move_item(&id(50), at(open, 0)),
            Err(EditError::Locked(lk))
        );
        assert_eq!(
            l.move_item(&id(50), at(Container::Dock, 0)),
            Err(EditError::Locked(lk))
        );
        // Into a locked page.
        assert_eq!(
            l.move_item(&id(1), at(on_locked, 0)),
            Err(EditError::Locked(lk))
        );
        assert_eq!(
            l.move_item(&id(1), at(on_locked, 99)),
            Err(EditError::Locked(lk))
        );
        assert_eq!(
            l.move_to_new_page(&id(50), 0, &mut keys),
            Err(EditError::Locked(lk))
        );
        assert!(matches!(l.to_library(&id(50)), Err(EditError::Locked(_))));
        assert!(matches!(
            l.create_folder(&id(1), &id(50), "x", &mut keys),
            Err(EditError::Locked(_))
        ));
        assert!(matches!(
            l.create_folder(&id(50), &id(1), "x", &mut keys2),
            Err(EditError::Locked(_))
        ));
        assert!(matches!(
            l.pin(&id(50), Cell::new(0).unwrap()),
            Err(EditError::Locked(_))
        ));
        assert!(matches!(l.unpin(&id(60)), Err(EditError::Locked(_))));
        assert!(matches!(
            l.from_library(app(77), at(on_locked, 0)),
            Err(EditError::Locked(_))
        ));
    }

    #[test]
    fn edits_beside_a_locked_page_keep_it_as_it_was() {
        let l = locked_layout();
        let out = l.move_item(&id(1), at(page_at(&l, 3), 0)).unwrap();
        assert_eq!(show(&out), "dock[90] p[2] p[50 51] p[60] p[1 3]");
        assert!(Arc::ptr_eq(&l.pages()[1], &out.pages()[1]));
        assert!(Arc::ptr_eq(&l.pages()[2], &out.pages()[2]));
        // A page added around it does not touch it either.
        let mut k = KeyAlloc::new();
        let out = l.move_to_new_page(&id(1), 1, &mut k).unwrap();
        assert!(Arc::ptr_eq(&l.pages()[1], &out.pages()[2]));
    }

    #[test]
    fn a_read_only_layout_refuses_edits() {
        let (l, _) = two_pages();
        let ro = Layout::from_decoded(
            l.grid().clone(),
            l.dock_arc().clone(),
            l.pages().to_vec(),
            Some(ReadOnly::UnknownTopLevel),
        );
        assert_eq!(
            ro.move_item(&id(1), at(Container::Dock, 0)),
            Err(EditError::ReadOnly(ReadOnly::UnknownTopLevel))
        );
        assert!(matches!(
            ro.pin(&id(1), Cell::new(0).unwrap()),
            Err(EditError::ReadOnly(_))
        ));
    }

    #[test]
    fn new_page_as_a_drop_target() {
        let (l, mut k) = two_pages();
        let a = l.move_to_new_page(&id(1), 2, &mut k).unwrap();
        assert_eq!(show(&a), "dock[90 91] p[2 3] p[4 5] p[1]");
        let b = l.move_to_new_page(&id(4), 0, &mut k).unwrap();
        assert_eq!(show(&b), "dock[90 91] p[4] p[1 2 3] p[5]");
        // The new key is fresh.
        let keys: Vec<u32> = b.pages().iter().map(|p| p.key().get()).collect();
        assert_eq!(keys.len(), 3);
        assert!(
            keys.iter()
                .all(|x| keys.iter().filter(|y| *y == x).count() == 1)
        );
        assert_eq!(
            l.move_to_new_page(&id(1), 3, &mut k),
            Err(EditError::IndexOutOfRange { index: 3, max: 2 })
        );
    }

    #[test]
    fn new_page_key_never_collides_even_from_a_stale_allocator() {
        let (l, _) = two_pages();
        let mut fresh = KeyAlloc::new();
        let out = l.move_to_new_page(&id(1), 2, &mut fresh).unwrap();
        let keys: Vec<u32> = out.pages().iter().map(|p| p.key().get()).collect();
        assert_eq!(keys.len(), 3);
        assert!(keys[2] > keys[0] && keys[2] > keys[1]);
    }

    #[test]
    fn a_new_page_never_takes_the_key_of_the_page_its_tile_left() {
        let mut k = KeyAlloc::new();
        let l = layout(
            vec![],
            vec![apps_page(&mut k, 1, 2), apps_page(&mut k, 3, 1)],
        );
        let old: Vec<PageKey> = l.pages().iter().map(|p| p.key()).collect();
        let out = l.move_to_new_page(&id(3), 0, &mut KeyAlloc::new()).unwrap();
        assert_eq!(show(&out), "dock[] p[3] p[1 2]");
        assert!(!old.contains(&out.pages()[0].key()));
    }

    #[test]
    fn the_only_tile_of_a_page_moves_to_a_new_page_without_growing_the_layout() {
        let (l, mut k) = two_pages();
        let a = l.move_item(&id(4), at(page_at(&l, 0), 0)).unwrap();
        let single = a.move_item(&id(5), at(page_at(&a, 0), 0)).unwrap();
        let out = single.move_to_new_page(&id(5), 0, &mut k).unwrap();
        assert_eq!(show(&out), "dock[90 91] p[5] p[4 1 2 3]");
    }

    #[test]
    fn new_page_past_the_page_limit_is_refused() {
        let mut k = KeyAlloc::new();
        let l = layout(
            vec![],
            (0..15).map(|i| apps_page(&mut k, i * 10, 2)).collect(),
        );
        assert_eq!(
            l.move_to_new_page(&id(0), 15, &mut k),
            Err(EditError::Invalid(LayoutError::TooManyPages {
                found: 16,
                max: 15
            }))
        );
    }

    #[test]
    fn app_library_round_trip() {
        let (l, _) = two_pages();
        let (off, icon_1) = l.to_library(&id(2)).unwrap();
        assert_eq!(show(&off), "dock[90 91] p[1 3] p[4 5]");
        let back = off.from_library(icon_1, at(page_at(&off, 0), 1)).unwrap();
        assert_eq!(back, l);
    }

    #[test]
    fn to_library_from_dock_folder_and_with_emptied_containers() {
        let (l, key) = with_folder();
        let (a, _) = l.to_library(&id(90)).unwrap();
        assert_eq!(show(&a), "dock[] p[1 F1(10 11/12) 2] p[3]");
        let (b, _) = l.to_library(&id(12)).unwrap();
        assert_eq!(show(&b), "dock[90] p[1 F1(10 11) 2] p[3]");
        let (c, _) = l.to_library(&id(3)).unwrap();
        assert_eq!(c.pages().len(), 1);
        let _ = key;
    }

    #[test]
    fn only_apps_go_to_the_library() {
        let mut k = KeyAlloc::new();
        let l = layout(
            vec![],
            vec![page(
                &mut k,
                vec![
                    Tile::Icon(web_clip(1)),
                    wid(Small, 2),
                    Tile::Icon(unknown(3)),
                    Tile::Icon(offloaded(4)),
                ],
            )],
        );
        for n in [1, 2, 3] {
            assert_eq!(l.to_library(&id(n)), Err(EditError::NotAnApp(id(n))));
        }
        assert!(l.to_library(&id(4)).is_ok());
        assert_eq!(
            l.from_library(web_clip(9), at(page_at(&l, 0), 0)),
            Err(EditError::NotAnApp(id(9)))
        );
    }

    #[test]
    fn from_library_checks_limits_and_duplicates() {
        let (l, mut k) = two_pages();
        assert!(matches!(
            l.from_library(app(1), at(Container::Dock, 0)),
            Err(EditError::Invalid(LayoutError::DuplicateId(_)))
        ));
        assert!(matches!(
            l.from_library(app(80), at(Container::Dock, 9)),
            Err(EditError::IndexOutOfRange { .. })
        ));
        let out = l.from_library_to_new_page(app(80), 1, &mut k).unwrap();
        assert_eq!(show(&out), "dock[90 91] p[1 2 3] p[80] p[4 5]");
        let full = layout(dock(&[1, 2, 3, 4]), vec![]);
        assert!(matches!(
            full.from_library(app(80), at(Container::Dock, 0)),
            Err(EditError::Invalid(LayoutError::DockOverCapacity { .. }))
        ));
    }

    #[test]
    fn create_a_folder_on_a_page() {
        let (l, mut k) = two_pages();
        let out = l.create_folder(&id(1), &id(3), "Games", &mut k).unwrap();
        assert_eq!(show(&out), "dock[90 91] p[2 F1(3 1)] p[4 5]");
        let Tile::Folder(f) = &out.pages()[0].tiles()[1] else {
            panic!("folder expected");
        };
        assert_eq!(f.name(), &FolderName::Custom(Arc::from("Games")));
        assert_eq!(f.key_order(), ["displayName", "iconLists", "listType"]);
        let out = l.create_folder(&id(5), &id(2), "x", &mut k).unwrap();
        assert_eq!(show(&out), "dock[90 91] p[1 F2(2 5) 3] p[4]");
    }

    #[test]
    fn create_a_folder_in_the_dock_and_from_the_dock() {
        let (l, mut k) = two_pages();
        let out = l.create_folder(&id(1), &id(91), "x", &mut k).unwrap();
        assert_eq!(show(&out), "dock[90 F1(91 1)] p[2 3] p[4 5]");
        let out = l.create_folder(&id(90), &id(2), "x", &mut k).unwrap();
        assert_eq!(show(&out), "dock[91] p[1 F2(2 90) 3] p[4 5]");
    }

    #[test]
    fn create_a_folder_from_a_folder_child() {
        let (l, _) = with_folder();
        let mut k = KeyAlloc::new();
        // The folder's last icon on page 2 leaves, the folder page goes, the target stays.
        let out = l.create_folder(&id(12), &id(2), "x", &mut k).unwrap();
        assert_eq!(show(&out), "dock[90] p[1 F1(10 11) F2(2 12)] p[3]");
        // Folder has icons left on its first page.
        let out = l.create_folder(&id(10), &id(1), "x", &mut k).unwrap();
        assert_eq!(show(&out), "dock[90] p[F3(1 10) F1(11/12) 2] p[3]");
    }

    #[test]
    fn create_a_folder_when_the_source_folder_disappears_before_the_target() {
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[10]]);
        let l = layout(
            vec![],
            vec![page(&mut k, vec![Tile::Folder(f), icon(1), icon(2)])],
        );
        let out = l.create_folder(&id(10), &id(2), "x", &mut k).unwrap();
        assert_eq!(show(&out), "dock[] p[1 F2(2 10)]");
    }

    #[test]
    fn create_a_folder_errors() {
        let (l, _) = with_folder();
        let mut k = KeyAlloc::new();
        let fid = ItemId::Folder(match &l.pages()[0].tiles()[1] {
            Tile::Folder(f) => f.key(),
            _ => unreachable!(),
        });
        assert_eq!(
            l.create_folder(&id(1), &id(1), "x", &mut k),
            Err(EditError::SameItem(id(1)))
        );
        assert_eq!(
            l.create_folder(&id(1), &id(10), "x", &mut k),
            Err(EditError::CannotMakeFolder(id(10)))
        );
        assert_eq!(
            l.create_folder(&id(1), &fid, "x", &mut k),
            Err(EditError::CannotMakeFolder(fid.clone()))
        );
        assert_eq!(
            l.create_folder(&fid, &id(1), "x", &mut k),
            Err(EditError::CannotMakeFolder(fid))
        );
        assert_eq!(
            l.create_folder(&id(1), &id(77), "x", &mut k),
            Err(EditError::NoSuchItem(id(77)))
        );
        // Widgets cannot be dragged into a folder or onto an icon.
        let mut k2 = KeyAlloc::new();
        let w = layout(vec![], vec![page(&mut k2, vec![wid(Small, 5), icon(1)])]);
        assert_eq!(
            w.create_folder(&id(5), &id(1), "x", &mut k2),
            Err(EditError::CannotMakeFolder(id(5)))
        );
        assert_eq!(
            w.create_folder(&id(1), &id(5), "x", &mut k2),
            Err(EditError::CannotMakeFolder(id(5)))
        );
    }

    #[test]
    fn folder_keys_stay_fresh_even_with_a_stale_allocator() {
        let (l, _) = with_folder();
        let mut fresh = KeyAlloc::new();
        let out = l.create_folder(&id(1), &id(2), "x", &mut fresh).unwrap();
        let mut keys = Vec::new();
        for t in out.pages()[0].tiles() {
            if let Tile::Folder(f) = t {
                keys.push(f.key().get());
            }
        }
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
    }

    #[test]
    fn rename_a_folder() {
        let (l, key) = with_folder();
        let out = l.rename_folder(key, "Work").unwrap();
        let Tile::Folder(f) = &out.pages()[0].tiles()[1] else {
            panic!()
        };
        assert_eq!(f.name(), &FolderName::Custom(Arc::from("Work")));
        assert_eq!(f.key(), key);
        let mut k = KeyAlloc::new();
        let ghost = {
            k.folder();
            k.folder()
        };
        assert_eq!(
            l.rename_folder(ghost, "x"),
            Err(EditError::NoSuchFolder(ghost))
        );
    }

    #[test]
    fn dissolve_a_folder() {
        let (l, key) = with_folder();
        let out = l.dissolve_folder(key).unwrap();
        assert_eq!(show(&out), "dock[90] p[1 10 11 12 2] p[3]");
    }

    #[test]
    fn dissolve_needs_room() {
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[10, 11, 12]]);
        let key = f.key();
        let l = layout(vec![DockTile::Folder(f)], vec![page(&mut k, vec![icon(1)])]);
        assert_eq!(
            show(&l.dissolve_folder(key).unwrap()),
            "dock[10 11 12] p[1]"
        );
        let big = folder(&mut k, &[&[20, 21, 22, 23, 24]]);
        let bkey = big.key();
        let l = layout(vec![DockTile::Folder(big)], vec![]);
        assert!(matches!(
            l.dissolve_folder(bkey),
            Err(EditError::Invalid(LayoutError::DockOverCapacity { .. }))
        ));
    }

    fn cell(n: u8) -> Cell {
        Cell::new(n).unwrap()
    }

    #[test]
    fn pin_and_unpin() {
        let (l, _) = two_pages();
        let pinned = l.pin(&id(2), cell(10)).unwrap();
        assert_eq!(pinned.pages()[0].pins().get(&id(2)), Some(cell(10)));
        assert!(Arc::ptr_eq(&l.pages()[1], &pinned.pages()[1]));
        let moved = pinned.pin(&id(2), cell(11)).unwrap();
        assert_eq!(moved.pages()[0].pins().len(), 1);
        assert_eq!(moved.pages()[0].pins().get(&id(2)), Some(cell(11)));
        let free = moved.unpin(&id(2)).unwrap();
        assert_eq!(free, l);
        assert_eq!(l.unpin(&id(2)), Err(EditError::NotPinned(id(2))));
    }

    #[test]
    fn pin_errors() {
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[10]]);
        let fid = f.id();
        let l = layout(
            dock(&[90]),
            vec![page(
                &mut k,
                vec![icon(1), icon(2), wid(Medium, 3), Tile::Folder(f)],
            )],
        );
        assert_eq!(l.pin(&id(3), cell(0)), Err(EditError::NotPinnable(id(3))));
        assert_eq!(l.pin(&fid, cell(0)), Err(EditError::NotPinnable(fid)));
        assert_eq!(l.pin(&id(90), cell(0)), Err(EditError::NotOnPage(id(90))));
        assert_eq!(l.pin(&id(10), cell(0)), Err(EditError::NotOnPage(id(10))));
        assert_eq!(l.pin(&id(77), cell(0)), Err(EditError::NotOnPage(id(77))));
        assert!(matches!(
            l.pin(&id(1), cell(24)),
            Err(EditError::Invalid(LayoutError::PageDoesNotFit { .. }))
        ));
        // A second pin on the same cell is refused. The widget keeps its row pair clear.
        let one = l.pin(&id(1), cell(4)).unwrap();
        assert!(matches!(
            one.pin(&id(2), cell(4)),
            Err(EditError::Invalid(LayoutError::PageDoesNotFit {
                error: crate::place::PlaceError::PinOverlap(_),
                ..
            }))
        ));
    }

    #[test]
    fn a_pin_that_leaves_no_room_for_a_widget_is_refused() {
        let mut k = KeyAlloc::new();
        let l = layout(
            vec![],
            vec![page(&mut k, vec![wid(Large, 9), icon(1), icon(2)])],
        );
        // Large needs 4 free rows in a row: anchors 0, 4 and 8. A pin in row 2 blocks all three.
        assert!(matches!(
            l.pin(&id(1), cell(8)),
            Err(EditError::Invalid(LayoutError::PageDoesNotFit { .. }))
        ));
        assert!(l.pin(&id(1), cell(20)).is_ok());
    }

    #[test]
    fn moving_a_pinned_tile_clears_its_pin() {
        let (l, _) = two_pages();
        let pinned = l.pin(&id(2), cell(10)).unwrap();
        let same_page = pinned
            .move_item(&id(2), at(page_at(&pinned, 0), 0))
            .unwrap();
        assert!(same_page.pages()[0].pins().is_empty());
        let other = pinned
            .move_item(&id(2), at(page_at(&pinned, 1), 0))
            .unwrap();
        assert!(other.pages()[0].pins().is_empty());
        assert!(other.pages()[1].pins().is_empty());
        let (gone, _) = pinned.to_library(&id(2)).unwrap();
        assert!(gone.pages()[0].pins().is_empty());
    }

    #[test]
    fn a_pin_survives_other_edits_and_keeps_its_cell() {
        let (l, _) = two_pages();
        let pinned = l.pin(&id(3), cell(0)).unwrap();
        let out = pinned
            .move_item(&id(1), at(page_at(&pinned, 1), 0))
            .unwrap();
        assert_eq!(out.pages()[0].pins().get(&id(3)), Some(cell(0)));
    }

    #[test]
    fn edit_errors_leave_the_source_layout_alone() {
        let (l, _) = two_pages();
        let before = l.clone();
        let _ = l.move_item(&id(1), at(page_at(&l, 1), 99));
        let _ = l.pin(&id(1), cell(30));
        assert_eq!(l, before);
        assert!(
            l.pages()
                .iter()
                .zip(before.pages())
                .all(|(a, b)| Arc::ptr_eq(a, b))
        );
    }
}
