//! `replay`: apply a change list to a base (O§3).
//!
//! The base may differ from the layout the list was computed against. Each change then checks
//! what it needs of the base:
//!
//! - A change whose result is already there (the app is already off screen, the folder already
//!   has the new name) is skipped, and is not a conflict.
//! - A change whose item is not where the change says (`from`, `within`), or is not on screen,
//!   or whose target page or folder is gone or locked, does not apply. It comes back as a
//!   [`Conflict`] and the layout is not touched for it.
//! - A change that applies puts its item at `to`. If the container is shorter than the index
//!   (the phone holds fewer icons now), the item goes to the end. This is the only adjustment
//!   replay makes.
//! - If the result would break a layout limit (a full page, a fifth dock icon), the last change
//!   that put something into that page, dock or folder is dropped as a conflict, and replay
//!   tries again until the layout fits.
//!
//! Every conflict names its change. Nothing is applied half way: a change either applies in
//! full or is not applied.
//!
//! Replay runs in phases, so the order of the list does not matter. It makes the new pages and
//! folders, takes every moved item out, then puts items in, in ascending index per container, so
//! that an index in a change is a final index. Pins come last.
//!
//! Pages and folders are made only through [`Layout::new`] at the end. Locked pages (O§2.3) are
//! never edited: a change that reads from one or writes to one is a conflict, as in the edit ops.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::scratch::{Held, Loc, SFolder, SPage, Scratch, Slot};
use super::{Change, ChangeSet};
use crate::edit::{Container, ContainerKind, EditError, Place};
use crate::id::{Cell, FolderKey, ItemId, PageKey};
use crate::item::{DockTile, Folder, FolderName, Icon, Tile};
use crate::layout::{Layout, LayoutError, Page, Pins};

/// Items that are not on screen and that a change list may bring in: the App Library for
/// `FromLibrary`, any other source for `Added`. The caller fills it (from the inventory, or the
/// icons that `Session::to_library` returned). Replay reads the item from here by id.
#[derive(Clone, Debug, Default)]
pub struct Library {
    tiles: HashMap<ItemId, Tile>,
}

impl Library {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an item. A folder cannot come from the library: replay refuses it.
    pub fn insert(&mut self, tile: Tile) {
        self.tiles.insert(tile.id(), tile);
    }

    pub fn insert_icon(&mut self, icon: Icon) {
        self.insert(Tile::Icon(icon));
    }

    /// Every item of a layout except folders: the dock, the page tiles and the folder icons.
    pub fn from_layout(l: &Layout) -> Self {
        let mut lib = Self::new();
        for t in l.dock() {
            match t {
                DockTile::Icon(i) => lib.insert_icon(i.clone()),
                DockTile::Folder(f) => f.icons().for_each(|i| lib.insert_icon(i.clone())),
            }
        }
        for p in l.pages() {
            for t in p.tiles() {
                match t {
                    Tile::Folder(f) => f.icons().for_each(|i| lib.insert_icon(i.clone())),
                    other => lib.insert(other.clone()),
                }
            }
        }
        lib
    }

    pub fn get(&self, id: &ItemId) -> Option<&Tile> {
        self.tiles.get(id)
    }

    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }
}

/// A change that replay did not apply, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub change: Change,
    pub reason: ConflictReason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictReason {
    /// The item is not on screen in the base.
    ItemMissing,
    /// The item is on screen, but not in the container the change expects.
    ItemElsewhere {
        now: Container,
    },
    /// An app to bring in is on screen already, in another container than the change names.
    AlreadyOnScreen {
        at: Container,
    },
    /// The library does not hold the item.
    NotInLibrary,
    /// The item is not an app, or the library holds something that is not an app.
    NotAnApp,
    /// A folder cannot leave the layout with a `Removed`: its icons would go with it.
    NotRemovable,
    NoSuchPage(PageKey),
    NoSuchFolder(FolderKey),
    /// The page is locked: tidy shows it and does not edit it (O§2.3).
    Locked(PageKey),
    /// The target cannot hold the item: a widget in the dock or a folder, a folder in a folder.
    CannotHold(ContainerKind),
    /// The folder has another name than the one the change renames from.
    NameChanged {
        now: FolderName,
    },
    /// The item has another pin than the one the change removes.
    PinChanged {
        now: Cell,
    },
    NotPinnable,
    /// The folder still holds icons after the change list, so it cannot be dissolved.
    FolderNotEmpty,
    /// No icon was put in the new folder.
    FolderStaysEmpty,
    /// The change would break a layout limit given the base (a full page, a full dock, ...).
    BreaksLimit(LayoutError),
    /// The base is view-only: no change applies. Only [`Session`](crate::Session) reports this.
    BaseRefused(EditError),
}

/// The result of [`replay`]: the layout with the changes that applied, and the ones that did not.
#[derive(Clone, Debug, PartialEq)]
pub struct Replayed {
    pub layout: Layout,
    /// In the order of the change list.
    pub conflicts: Vec<Conflict>,
}

/// Apply `cs` to `before`. See the module docs for what happens to a change that no longer
/// applies. `lib` supplies the items of `FromLibrary` and `Added`.
///
/// `Err` only when the base refuses all edits (it is view-only), or when it breaks a limit by
/// itself, with no change applied.
pub fn replay(before: &Layout, cs: &ChangeSet, lib: &Library) -> Result<Replayed, EditError> {
    if let Some(r) = before.read_only() {
        return Err(EditError::ReadOnly(r.clone()));
    }
    let changes = cs.changes();
    let mut dropped: HashMap<usize, ConflictReason> = HashMap::new();
    loop {
        let mut scratch = Scratch::open(before);
        let plan = Plan::build(&scratch, changes, lib, &dropped);
        match plan.run(&mut scratch, before) {
            Ok((layout, mut found)) => {
                found.extend(plan.conflicts);
                found.extend(dropped);
                found.sort_by_key(|(i, _)| *i);
                let conflicts = found
                    .into_iter()
                    .map(|(i, reason)| Conflict {
                        change: changes[i].clone(),
                        reason,
                    })
                    .collect();
                return Ok(Replayed { layout, conflicts });
            }
            Err(Retry::Drop(i, reason)) => {
                dropped.insert(i, reason);
            }
            Err(Retry::Refuse(e)) => return Err(e),
        }
    }
}

// ---- the plan ---------------------------------------------------------------------------

#[derive(Debug)]
enum ActKind {
    NewPage {
        key: PageKey,
        index: u8,
    },
    NewFolder {
        key: FolderKey,
        name: FolderName,
        at: Place,
    },
    /// Take the item out and drop it.
    Take {
        item: ItemId,
    },
    /// Take the item out and put it at `to`.
    Move {
        item: ItemId,
        to: Place,
    },
    Put {
        tile: Tile,
        to: Place,
    },
    Rename {
        key: FolderKey,
        to: FolderName,
    },
    /// The folder must be empty at the end.
    MustBeGone {
        key: FolderKey,
    },
    Pin {
        item: ItemId,
        page: PageKey,
        cell: Cell,
    },
    Unpin {
        item: ItemId,
        page: PageKey,
        cell: Cell,
    },
}

#[derive(Debug)]
struct Act {
    /// Index of the change in the list.
    change: usize,
    kind: ActKind,
    /// The container the act takes an item out of.
    source: Option<Container>,
}

impl Act {
    /// The container the act puts something into.
    fn target(&self) -> Option<Container> {
        match &self.kind {
            ActKind::Move { to, .. } | ActKind::Put { to, .. } => Some(to.container),
            ActKind::NewFolder { at, .. } => Some(at.container),
            _ => None,
        }
    }
}

/// Why a try failed, and what to do about it.
enum Retry {
    /// Drop this change as a conflict and plan again.
    Drop(usize, ConflictReason),
    /// Give up: no change is to blame.
    Refuse(EditError),
}

#[derive(Default)]
struct Plan {
    acts: Vec<Act>,
    conflicts: Vec<(usize, ConflictReason)>,
}

type Found = Vec<(usize, ConflictReason)>;

/// What the plan knows exists before the acts run.
struct Known<'a> {
    scratch: &'a Scratch,
    new_pages: HashSet<PageKey>,
    new_folders: HashSet<FolderKey>,
}

impl Known<'_> {
    /// Whether `held` can go into `to`, and whether `to` exists and is not locked.
    fn check_target(&self, to: Container, held: Held) -> Result<(), ConflictReason> {
        let s = self.scratch;
        match to {
            Container::Dock => match held {
                Held::Other => Err(ConflictReason::CannotHold(ContainerKind::Dock)),
                _ => Ok(()),
            },
            Container::Page(key) => match s.page_index(key) {
                Some(p) if s.pages[p].locked() => Err(ConflictReason::Locked(key)),
                Some(_) => Ok(()),
                None if self.new_pages.contains(&key) => Ok(()),
                None => Err(ConflictReason::NoSuchPage(key)),
            },
            Container::Folder { key, .. } => {
                if held != Held::Icon {
                    return Err(ConflictReason::CannotHold(ContainerKind::Folder));
                }
                match s.find_folder(key) {
                    Some((top, _)) => s
                        .top_locked(top)
                        .map_or(Ok(()), |k| Err(ConflictReason::Locked(k))),
                    None if self.new_folders.contains(&key) => Ok(()),
                    None => Err(ConflictReason::NoSuchFolder(key)),
                }
            }
        }
    }
}

impl Plan {
    fn build(
        s: &Scratch,
        changes: &[Change],
        lib: &Library,
        dropped: &HashMap<usize, ConflictReason>,
    ) -> Self {
        let mut plan = Plan::default();
        let mut known = Known {
            scratch: s,
            new_pages: HashSet::new(),
            new_folders: HashSet::new(),
        };
        let live = || {
            changes
                .iter()
                .enumerate()
                .filter(|(i, _)| !dropped.contains_key(i))
        };
        // New pages first, then new folders (they may sit on a new page), then the rest: the
        // other changes may put items in them.
        for (i, c) in live() {
            if let Change::PageAdded { key, index } = c
                && s.page_index(*key).is_none()
                && known.new_pages.insert(*key)
            {
                plan.act(
                    i,
                    ActKind::NewPage {
                        key: *key,
                        index: *index,
                    },
                );
            }
        }
        for (i, c) in live() {
            if let Change::FolderCreated { key, name, at } = c
                && s.find_folder(*key).is_none()
            {
                match known.check_target(at.container, Held::Folder) {
                    Ok(()) => {
                        known.new_folders.insert(*key);
                        plan.act(
                            i,
                            ActKind::NewFolder {
                                key: *key,
                                name: name.clone(),
                                at: *at,
                            },
                        );
                    }
                    Err(r) => plan.conflicts.push((i, r)),
                }
            }
        }
        for (i, c) in live() {
            if let Err(r) = plan.change(i, c, &known, lib) {
                plan.conflicts.push((i, r));
            }
        }
        plan
    }

    fn act(&mut self, change: usize, kind: ActKind) {
        self.acts.push(Act {
            change,
            kind,
            source: None,
        });
    }

    /// An act that takes an item out of `source`.
    fn act_from(&mut self, change: usize, kind: ActKind, source: Container) {
        self.acts.push(Act {
            change,
            kind,
            source: Some(source),
        });
    }

    /// Plan one change that is not a new page or folder.
    #[allow(clippy::too_many_lines)] // one arm per change
    fn change(
        &mut self,
        i: usize,
        c: &Change,
        known: &Known<'_>,
        lib: &Library,
    ) -> Result<(), ConflictReason> {
        let s = known.scratch;
        match c {
            Change::Moved { item, from, to } => {
                let loc = present(s, item)?;
                let now = s.container_of(loc);
                if !same_container(now, from.container) && !same_container(now, to.container) {
                    return Err(ConflictReason::ItemElsewhere { now });
                }
                known.check_target(to.container, s.held_at(loc))?;
                self.act_from(
                    i,
                    ActKind::Move {
                        item: item.clone(),
                        to: *to,
                    },
                    now,
                );
            }
            Change::Reordered {
                item, within, to, ..
            } => {
                let loc = present(s, item)?;
                let now = s.container_of(loc);
                if !same_container(now, *within) {
                    return Err(ConflictReason::ItemElsewhere { now });
                }
                self.act_from(
                    i,
                    ActKind::Move {
                        item: item.clone(),
                        to: Place {
                            container: *within,
                            index: *to,
                        },
                    },
                    now,
                );
            }
            Change::ToLibrary { item, from } | Change::Removed { item, from } => {
                let Some(loc) = s.locate(item) else {
                    return Ok(()); // already off screen
                };
                if let Some(k) = s.lock_of(loc) {
                    return Err(ConflictReason::Locked(k));
                }
                let now = s.container_of(loc);
                if !same_container(now, from.container) {
                    return Err(ConflictReason::ItemElsewhere { now });
                }
                if matches!(c, Change::ToLibrary { .. }) && !s.library_app_at(loc) {
                    return Err(ConflictReason::NotAnApp);
                }
                if matches!(c, Change::Removed { .. }) && s.held_at(loc) == Held::Folder {
                    return Err(ConflictReason::NotRemovable);
                }
                self.act_from(i, ActKind::Take { item: item.clone() }, now);
            }
            Change::FromLibrary { item, to } | Change::Added { item, to } => {
                if let Some(loc) = s.locate(item) {
                    let now = s.container_of(loc);
                    return if same_container(now, to.container) {
                        Ok(()) // already there
                    } else {
                        Err(ConflictReason::AlreadyOnScreen { at: now })
                    };
                }
                let tile = lib.get(item).ok_or(ConflictReason::NotInLibrary)?;
                let from_library = matches!(c, Change::FromLibrary { .. });
                let ok = match tile {
                    Tile::Folder(_) => false,
                    Tile::Icon(icon) => !from_library || icon.is_library_app(),
                    _ => !from_library,
                };
                if !ok {
                    return Err(ConflictReason::NotAnApp);
                }
                known.check_target(to.container, Held::of(tile))?;
                self.act(
                    i,
                    ActKind::Put {
                        tile: tile.clone(),
                        to: *to,
                    },
                );
            }
            Change::FolderRenamed { key, from, to } => {
                let (top, fi) = s
                    .find_folder(*key)
                    .ok_or(ConflictReason::NoSuchFolder(*key))?;
                if let Some(k) = s.top_locked(top) {
                    return Err(ConflictReason::Locked(k));
                }
                let now = &s
                    .folder(top, fi)
                    .map_or_else(|| unreachable!("a found folder exists"), |f| f.name.clone());
                if now == to {
                    return Ok(());
                }
                if now != from {
                    return Err(ConflictReason::NameChanged { now: now.clone() });
                }
                self.act(
                    i,
                    ActKind::Rename {
                        key: *key,
                        to: to.clone(),
                    },
                );
            }
            Change::FolderDissolved { key, .. } => {
                if let Some((top, _)) = s.find_folder(*key) {
                    if let Some(k) = s.top_locked(top) {
                        return Err(ConflictReason::Locked(k));
                    }
                    self.act(i, ActKind::MustBeGone { key: *key });
                }
            }
            Change::Pinned { item, page, cell } => self.act(
                i,
                ActKind::Pin {
                    item: item.clone(),
                    page: *page,
                    cell: *cell,
                },
            ),
            Change::Unpinned { item, page, cell } => self.act(
                i,
                ActKind::Unpin {
                    item: item.clone(),
                    page: *page,
                    cell: *cell,
                },
            ),
            // Planned before the others, or a summary.
            Change::PageCount { .. } | Change::PageAdded { .. } | Change::FolderCreated { .. } => {}
        }
        Ok(())
    }
}

/// Whether two places are in the same container. The pages of a folder have no identity: one
/// shifts when a page before it empties, so a folder page counts as its folder.
fn same_container(a: Container, b: Container) -> bool {
    match (a, b) {
        (Container::Folder { key: x, .. }, Container::Folder { key: y, .. }) => x == y,
        _ => a == b,
    }
}

/// The item's place in the base, if it is on screen and its page is not locked.
fn present(s: &Scratch, item: &ItemId) -> Result<Loc, ConflictReason> {
    let loc = s.locate(item).ok_or(ConflictReason::ItemMissing)?;
    match s.lock_of(loc) {
        Some(k) => Err(ConflictReason::Locked(k)),
        None => Ok(loc),
    }
}

// ---- running the plan -------------------------------------------------------------------

/// An item on its way from its old place to its new one.
struct Pending {
    change: usize,
    to: Place,
    slot: Slot,
}

impl Pending {
    /// Pages and the dock before folders (a folder must exist before an icon goes in), then one
    /// container after another, then ascending index: an index is a final index.
    fn order(&self) -> (u8, u8, u32, u8, u8, usize) {
        let to = self.to;
        match to.container {
            Container::Dock => (0, 0, 0, 0, to.index, self.change),
            Container::Page(k) => (0, 1, k.get(), 0, to.index, self.change),
            Container::Folder { key, page } => (1, 2, key.get(), page, to.index, self.change),
        }
    }
}

impl Plan {
    fn run(&self, s: &mut Scratch, before: &Layout) -> Result<(Layout, Found), Retry> {
        let mut pending = self.make(s);
        self.take_out(s, &mut pending)?;
        place(s, pending)?;
        let found = self.finish_acts(s);
        match finish(s, before) {
            Ok(layout) => Ok((layout, found)),
            Err(e) => Err(self.blame(&e)),
        }
    }

    /// Make the new pages, and list what has to be put in: new folders and library items.
    fn make(&self, s: &mut Scratch) -> Vec<Pending> {
        let mut pending = Vec::new();
        for act in &self.acts {
            match &act.kind {
                ActKind::NewPage { key, index } => {
                    let page = Arc::new(Page::new(*key, vec![], Pins::default()));
                    let mut sp = SPage::new(page, Some(usize::from(*index)));
                    sp.dirty = true;
                    s.pages.push(sp);
                }
                ActKind::NewFolder { key, name, at } => {
                    let (rest, key_order) = Folder::created_parts();
                    pending.push(Pending {
                        change: act.change,
                        to: *at,
                        slot: Slot::Folder(SFolder {
                            key: *key,
                            name: name.clone(),
                            rest,
                            key_order,
                            pages: vec![],
                        }),
                    });
                }
                ActKind::Put { tile, to } => pending.push(Pending {
                    change: act.change,
                    to: *to,
                    slot: Slot::from_tile(tile.clone()),
                }),
                _ => {}
            }
        }
        pending
    }

    /// Take every moved item out, icons before folder tiles: a moved folder carries its icons,
    /// and an icon that leaves it must be found in it. Then shape the folders: pages that
    /// emptied go, and so do folders that no change puts an icon in (see
    /// [`Scratch::compact_folders`] and [`Scratch::drop_empty_folders`]).
    fn take_out(&self, s: &mut Scratch, pending: &mut Vec<Pending>) -> Result<(), Retry> {
        let mut takes: Vec<(&Act, &ItemId)> = self
            .acts
            .iter()
            .filter_map(|a| match &a.kind {
                ActKind::Take { item } | ActKind::Move { item, .. } => Some((a, item)),
                _ => None,
            })
            .collect();
        takes.sort_by_key(|(_, item)| matches!(item, ItemId::Folder(_)));
        for (act, item) in takes {
            let slot = s
                .locate(item)
                .and_then(|loc| s.take(loc, item))
                .ok_or(Retry::Drop(act.change, ConflictReason::ItemMissing))?;
            if let ActKind::Move { to, .. } = &act.kind {
                pending.push(Pending {
                    change: act.change,
                    to: *to,
                    slot,
                });
            }
        }
        let mut bound: HashMap<FolderKey, HashSet<usize>> = HashMap::new();
        for p in &*pending {
            if let Container::Folder { key, page } = p.to.container {
                bound.entry(key).or_default().insert(usize::from(page));
            }
        }
        s.compact_folders(&bound);
        for p in pending.iter_mut() {
            if let Slot::Folder(f) = &mut p.slot {
                f.compact(bound.get(&f.key));
            }
        }
        let targeted: HashSet<FolderKey> = bound.keys().copied().collect();
        s.drop_empty_folders(&targeted);
        pending.retain(|p| {
            !matches!(&p.slot, Slot::Folder(f) if f.icon_count() == 0 && !targeted.contains(&f.key))
        });
        Ok(())
    }

    /// The acts that run on the finished placement: renames, pins, and checks. Returns the
    /// conflicts they found.
    fn finish_acts(&self, s: &mut Scratch) -> Found {
        let mut found: Found = Vec::new();
        for act in &self.acts {
            match &act.kind {
                ActKind::Rename { key, to } => {
                    if let Some((top, fi)) = s.find_folder(*key)
                        && let Some(f) = s.folder_mut(top, fi)
                    {
                        f.name = to.clone();
                    }
                }
                ActKind::Pin { item, page, cell } => {
                    if let Err(r) = pin(s, item, *page, *cell) {
                        found.push((act.change, r));
                    }
                }
                ActKind::Unpin { item, page, cell } => {
                    if let Err(r) = unpin(s, item, *page, *cell) {
                        found.push((act.change, r));
                    }
                }
                ActKind::MustBeGone { key } if icons_in(s, *key) > 0 => {
                    found.push((act.change, ConflictReason::FolderNotEmpty));
                }
                ActKind::NewFolder { key, .. } if icons_in(s, *key) == 0 => {
                    found.push((act.change, ConflictReason::FolderStaysEmpty));
                }
                _ => {}
            }
        }
        found
    }

    /// The change to drop for a layout that breaks a limit: the last one that put something
    /// where the limit broke. A pin on a page comes before an item put there.
    fn blame(&self, e: &LayoutError) -> Retry {
        let last = |pred: &dyn Fn(&Act) -> bool| {
            self.acts.iter().filter(|a| pred(a)).map(|a| a.change).max()
        };
        let pins_on = |page: PageKey| {
            last(&|a| matches!(&a.kind, ActKind::Pin { page: p, .. } if *p == page))
        };
        let into = |c: Container| last(&|a| a.target() == Some(c));
        let culprit = match e {
            LayoutError::PageDoesNotFit { page, .. } | LayoutError::PinNotPinnable { page, .. } => {
                // An item that leaves can break a page too: first fit is not monotone.
                let c = Container::Page(*page);
                pins_on(*page).or_else(|| last(&|a| a.target() == Some(c) || a.source == Some(c)))
            }
            LayoutError::DockOverCapacity { .. } => into(Container::Dock),
            LayoutError::TooManyPages { .. } => last(&|a| {
                matches!(a.target(), Some(Container::Page(k))
                    if self.acts.iter().any(|n| matches!(&n.kind, ActKind::NewPage { key, .. } if *key == k)))
            }),
            LayoutError::FolderPageOverCapacity { folder, .. } => last(
                &|a| matches!(a.target(), Some(Container::Folder { key, .. }) if key == *folder),
            ),
            LayoutError::DuplicateId(id) => last(&|a| match &a.kind {
                ActKind::Put { tile, .. } => tile.id() == *id,
                ActKind::Move { item, .. } => item == id,
                _ => false,
            }),
            _ => None,
        };
        match culprit {
            Some(i) => Retry::Drop(i, ConflictReason::BreaksLimit(e.clone())),
            None => Retry::Refuse(EditError::Invalid(e.clone())),
        }
    }
}

/// Put every item at its place, in an order that makes an index in a change a final index.
fn place(s: &mut Scratch, mut pending: Vec<Pending>) -> Result<(), Retry> {
    pending.sort_by_key(Pending::order);
    for p in pending {
        let to = p.to.container;
        s.insert(p.slot, p.to).map_err(|_| {
            let reason = match to {
                Container::Page(k) => ConflictReason::NoSuchPage(k),
                Container::Folder { key, .. } => ConflictReason::NoSuchFolder(key),
                Container::Dock => ConflictReason::CannotHold(ContainerKind::Dock),
            };
            Retry::Drop(p.change, reason)
        })?;
    }
    Ok(())
}

/// Icons in the folder, 0 when there is no such folder.
fn icons_in(s: &Scratch, key: FolderKey) -> usize {
    s.find_folder(key)
        .and_then(|(top, i)| s.folder(top, i))
        .map_or(0, SFolder::icon_count)
}

fn pin(s: &mut Scratch, item: &ItemId, page: PageKey, cell: Cell) -> Result<(), ConflictReason> {
    let loc = s.locate(item).ok_or(ConflictReason::ItemMissing)?;
    let Loc::Tile { page: pi, idx } = loc else {
        return Err(ConflictReason::ItemElsewhere {
            now: s.container_of(loc),
        });
    };
    if s.pages[pi].key != page {
        return Err(ConflictReason::ItemElsewhere {
            now: s.container_of(loc),
        });
    }
    if s.pages[pi].locked() {
        return Err(ConflictReason::Locked(page));
    }
    let pinnable = matches!(&s.pages[pi].slots[idx], Slot::Tile(t) if t.is_pinnable());
    if !pinnable {
        return Err(ConflictReason::NotPinnable);
    }
    if s.pages[pi].pins.get(item) != Some(cell) {
        s.page_mut(pi).pins.set(item.clone(), cell);
    }
    Ok(())
}

fn unpin(s: &mut Scratch, item: &ItemId, page: PageKey, cell: Cell) -> Result<(), ConflictReason> {
    let Some(Loc::Tile { page: pi, .. }) = s.locate(item) else {
        return Ok(()); // not on a page: nothing to unpin
    };
    if s.pages[pi].key != page {
        return Ok(());
    }
    if s.pages[pi].locked() {
        return Err(ConflictReason::Locked(page));
    }
    match s.pages[pi].pins.get(item) {
        None => Ok(()),
        Some(c) if c == cell => {
            s.page_mut(pi).pins.remove(item);
            Ok(())
        }
        Some(now) => Err(ConflictReason::PinChanged { now }),
    }
}

/// Build the layout from the scratch copy, through [`Layout::new`].
fn finish(s: &mut Scratch, before: &Layout) -> Result<Layout, LayoutError> {
    let dock = if s.dock_dirty {
        let tiles: Vec<DockTile> = std::mem::take(&mut s.dock)
            .into_iter()
            // The dock only ever gets slots that `Scratch::insert` accepted for it.
            .filter_map(|slot| slot.into_tile()?.into_dock().ok())
            .collect();
        Arc::new(tiles)
    } else {
        before.dock_arc().clone()
    };
    let mut old: Vec<Arc<Page>> = Vec::new();
    let mut fresh: Vec<(usize, Arc<Page>)> = Vec::new();
    for sp in std::mem::take(&mut s.pages) {
        let page = if sp.dirty && !sp.locked() {
            let mut p = (*sp.arc).clone();
            p.tiles = sp.slots.into_iter().filter_map(Slot::into_tile).collect();
            p.pins = sp.pins;
            Arc::new(p)
        } else {
            sp.arc
        };
        if page.is_empty() {
            continue;
        }
        match sp.fresh_at {
            Some(at) => fresh.push((at, page)),
            None => old.push(page),
        }
    }
    // `at` counts the pages of the target layout, so insert in ascending order.
    fresh.sort_by_key(|(at, _)| *at);
    for (at, page) in fresh {
        old.insert(at.min(old.len()), page);
    }
    Layout::new(before.grid().clone(), dock, old)
}
