//! `replay`: apply a change list to a base (O§3).
//!
//! The base may differ from the layout the list was computed against. Replay then holds to one
//! rule: it never puts an item somewhere other than the change meant, takes another item than
//! the change took, shows an item twice, or drops the effect of a change it reports as applied.
//! A change it cannot apply under that rule is a [`Conflict`]. It does so with two checks per
//! change, not with a rule per case.
//!
//! Preconditions, on the base, before anything moves:
//!
//! - The item is the one the change names: its id is on screen (or, for an item to bring in, in
//!   the [`Library`]) and has the [`ItemKind`](super::ItemKind) the change names. A widget and
//!   an app may share a display id; a change of one never applies to the other.
//! - The item is the only one on screen with its identity (its display id, or the content of an
//!   item without one). Decode gives every copy of an item it reads twice an anonymous id, and
//!   such an id counts copies in reading order, so after a re-read it may name another copy.
//!   Any copy on screen, under any id, is a conflict. An item to bring in that is on screen
//!   under any id is one too.
//! - The source and the target exist, are not locked, and can hold the item.
//!
//! A change whose result is already there (the app is already off screen, the folder already has
//! the new name) needs no act. The postconditions still check it.
//!
//! Then replay plans the acts, runs them on a scratch copy (see below), and checks the
//! postconditions on the result. For every change it applied:
//!
//! - An item it moves or brings in is in the container it names, at a slot no later than the one
//!   it names, has the kind it names, and is the only item with its identity. In a folder, the
//!   page is the page the change names, and the icons that share the page in the target (from
//!   [`diff`](super::diff)) and in the result are the same ones, as far as both have them.
//! - An item it removes is gone, and no item of its identity is on screen.
//! - A folder it makes or moves is where it names; a folder it renames exists with the new name;
//!   a folder it dissolves is gone. A pin it sets holds; a pin it removes is gone. A page it adds
//!   sits between the pages that the target has around it.
//!
//! A change whose postcondition does not hold becomes a conflict, and replay plans again without
//! it, until every postcondition holds. Each round drops at least one change, so it ends. A
//! change that depends on a dropped one (an icon bound for a folder page that a dropped move
//! would have emptied) fails its own postcondition in the next round and is dropped too.
//!
//! Limits are greedy. If the result would break a layout limit (a full page, a fifth dock icon,
//! a full folder page), the changes that put the items there that do not fit are dropped as
//! conflicts: per page, dock or folder page, the items in slot order are kept while they fit.
//! An item bound for a slot behind an arrival that was dropped takes the slot one earlier, so
//! that the next round places what the trim kept. Each change dropped for a limit gets one more
//! try once the rest is settled, and stays if everything else still applies. New pins are set
//! after the limits are checked, so a pin that would make room does not save an arrival; a new
//! pin that does not fit is dropped by itself.
//!
//! An index past the end of its container goes to the end. A folder page is never made up: an
//! icon goes to the folder page the change names or, if that page is not there, does not apply.
//! Every conflict names its change. Nothing is applied half way.
//!
//! Replay runs in phases, so the order of the list does not matter. It makes the new pages and
//! folders, takes every moved item out, then puts items in, in ascending index per container, so
//! that an index in a change is a final index. Pins come last.
//!
//! Pages and folders are made only through [`Layout::new`] at the end. Locked pages (O§2.3) are
//! never edited: a change that reads from one or writes to one is a conflict, as in the edit ops.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use super::post;
use super::scratch::{Held, Loc, SFolder, SPage, Scratch, Slot, identity};
use super::{Change, ChangeSet, Identity, Intent, ItemKind};
use crate::edit::{Container, ContainerKind, EditError, Place};
use crate::id::{Cell, FolderKey, ItemId, PageKey};
use crate::item::{DockTile, Folder, FolderName, Icon, Tile};
use crate::layout::{Grid, Layout, LayoutError, Page, Pins};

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
    /// The item with this id is another kind of item now: an app where a widget was.
    KindChanged {
        now: ItemKind,
    },
    /// On this base the change would not put the item where the target has it: the item would
    /// land at `at`, at a later slot or beside other icons than in the target.
    Misplaced {
        at: Place,
    },
    /// The item is on screen, but not in the container the change expects.
    ItemElsewhere {
        now: Container,
    },
    /// An app to bring in is on screen already, in another container than the change names.
    AlreadyOnScreen {
        at: Container,
    },
    /// The phone shows the item more than once (under any id), and the change cannot tell which
    /// copy it means.
    Duplicated {
        copies: usize,
    },
    /// The library does not hold the item.
    NotInLibrary,
    /// The item is not an app, or the library holds something that is not an app.
    NotAnApp,
    /// A folder cannot leave the layout with a `Removed`: its icons would go with it.
    NotRemovable,
    NoSuchPage(PageKey),
    NoSuchFolder(FolderKey),
    /// The folder has fewer pages now: the page the change names is not there.
    NoSuchFolderPage {
        folder: FolderKey,
        page: u8,
    },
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
    /// The folder holds no icon after the other changes (its icons left it on the phone), so
    /// it is gone. A move or rename of it does not apply.
    FolderEmptied,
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
    let mut best = settle(before, cs, lib, HashMap::new())?;
    // One more try for each change dropped for a limit: what made it not fit may be gone. The
    // try is kept if it applies the change and every change that applied before.
    let mut limited: Vec<usize> = best
        .dropped
        .iter()
        .filter(|(_, r)| matches!(r, ConflictReason::BreaksLimit(_)))
        .map(|(i, _)| *i)
        .collect();
    limited.sort_unstable();
    for i in limited {
        let mut dropped = best.dropped.clone();
        if dropped.remove(&i).is_none() {
            continue;
        }
        if let Ok(t) = settle(before, cs, lib, dropped)
            && !t.off.contains_key(&i)
            && t.off.keys().all(|k| best.off.contains_key(k))
        {
            best = t;
        }
    }
    let conflicts = best
        .off
        .into_iter()
        .map(|(i, reason)| Conflict {
            change: cs.changes()[i].clone(),
            reason,
        })
        .collect();
    Ok(Replayed {
        layout: best.layout,
        conflicts,
    })
}

/// A replay whose every applied change holds its postcondition.
struct Settled {
    layout: Layout,
    /// Every change not applied, with its reason.
    off: BTreeMap<usize, ConflictReason>,
    /// The changes that a try or a postcondition dropped. The rest of `off` follows from these.
    dropped: HashMap<usize, ConflictReason>,
}

/// Plan, run and check until every applied change holds its postcondition.
fn settle(
    before: &Layout,
    cs: &ChangeSet,
    lib: &Library,
    mut dropped: HashMap<usize, ConflictReason>,
) -> Result<Settled, EditError> {
    loop {
        let mut scratch = Scratch::open(before);
        let plan = Plan::build(&scratch, cs, lib, &dropped);
        let drops = match plan.run(&mut scratch, before) {
            Ok((layout, found)) => {
                let mut off: BTreeMap<usize, ConflictReason> =
                    dropped.iter().map(|(i, r)| (*i, r.clone())).collect();
                for (i, r) in plan.conflicts.into_iter().chain(found) {
                    off.entry(i).or_insert(r);
                }
                let broken = post::broken(before, &layout, cs, |i| off.contains_key(&i));
                if broken.is_empty() {
                    return Ok(Settled {
                        layout,
                        off,
                        dropped,
                    });
                }
                broken
            }
            Err(Retry::Drop(drops)) => drops,
            Err(Retry::Refuse(e)) => return Err(e),
        };
        for (i, r) in drops {
            dropped.entry(i).or_insert(r);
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
    /// Drop these changes as conflicts and plan again. Never empty.
    Drop(Found),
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
    intent: &'a Intent,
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
        cs: &ChangeSet,
        lib: &Library,
        dropped: &HashMap<usize, ConflictReason>,
    ) -> Self {
        let changes = cs.changes();
        let mut plan = Plan::default();
        let mut known = Known {
            scratch: s,
            intent: cs.intent(),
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
        plan.close_gaps(s, changes, dropped);
        plan
    }

    /// An arrival that does not apply leaves its slot empty: the items bound for later slots of
    /// its container move one slot up, as they would in the target without it. Then the next
    /// round places the items as [`Plan::trim_page`] kept them.
    fn close_gaps(
        &mut self,
        s: &Scratch,
        changes: &[Change],
        dropped: &HashMap<usize, ConflictReason>,
    ) {
        let off: HashSet<usize> = dropped
            .keys()
            .copied()
            .chain(self.conflicts.iter().map(|(i, _)| *i))
            .collect();
        let mut gaps: HashMap<Container, Vec<u8>> = HashMap::new();
        for &i in &off {
            let (to, item) = match &changes[i] {
                Change::FolderCreated { at, .. } => (*at, None),
                Change::Moved { item, to, .. }
                | Change::FromLibrary { item, to }
                | Change::Added { item, to, .. } => (*to, Some(item)),
                _ => continue,
            };
            // An item that stays in the container holds a slot there anyway.
            let stays = item
                .and_then(|item| s.locate(item))
                .is_some_and(|loc| same_container(s.container_of(loc), to.container));
            if !stays {
                gaps.entry(to.container).or_default().push(to.index);
            }
        }
        if gaps.is_empty() {
            return;
        }
        for act in &mut self.acts {
            let to = match &mut act.kind {
                ActKind::Move { to, .. } | ActKind::Put { to, .. } => to,
                ActKind::NewFolder { at, .. } => at,
                _ => continue,
            };
            if let Some(g) = gaps.get(&to.container) {
                let before = g.iter().filter(|&&j| j < to.index).count();
                to.index -= super::small(before);
            }
        }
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

    /// Plan one change that is not a new page or folder. Checks the preconditions (see the
    /// module docs).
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
            Change::Moved {
                item,
                kind,
                from,
                to,
            } => {
                let loc = present(known, item, *kind)?;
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
                item,
                kind,
                within,
                to,
                ..
            } => {
                let loc = present(known, item, *kind)?;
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
            Change::ToLibrary { item, from } | Change::Removed { item, from, .. } => {
                let kind = match c {
                    Change::Removed { kind, .. } => *kind,
                    _ => ItemKind::App,
                };
                if s.locate(item).is_none() {
                    // Already off screen, unless the phone shows it under another id.
                    let Some(id) = known_identity(known.intent, item) else {
                        return Err(ConflictReason::ItemMissing);
                    };
                    return match s.others(&id, item).as_slice() {
                        [] => Ok(()),
                        [one] => Err(ConflictReason::ItemElsewhere {
                            now: s.container_of(*one),
                        }),
                        many => Err(ConflictReason::Duplicated { copies: many.len() }),
                    };
                }
                let loc = present(known, item, kind)?;
                let now = s.container_of(loc);
                if !same_container(now, from.container) {
                    return Err(ConflictReason::ItemElsewhere { now });
                }
                if s.held_at(loc) == Held::Folder {
                    return Err(ConflictReason::NotRemovable);
                }
                self.act_from(i, ActKind::Take { item: item.clone() }, now);
            }
            Change::FromLibrary { item, to } | Change::Added { item, to, .. } => {
                let kind = match c {
                    Change::Added { kind, .. } => *kind,
                    _ => ItemKind::App,
                };
                if s.locate(item).is_some() {
                    let loc = present(known, item, kind)?;
                    let now = s.container_of(loc);
                    if !same_container(now, to.container) {
                        return Err(ConflictReason::AlreadyOnScreen { at: now });
                    }
                    // In the container already: it goes to the slot the change names, as in a
                    // move. Only then is the change in effect.
                    self.act_from(
                        i,
                        ActKind::Move {
                            item: item.clone(),
                            to: *to,
                        },
                        now,
                    );
                    return Ok(());
                }
                let tile = lib.get(item);
                let id = tile
                    .and_then(identity)
                    .or_else(|| known_identity(known.intent, item));
                if let Some(id) = id {
                    match s.others(&id, item).as_slice() {
                        [] => {}
                        [one] => {
                            return Err(ConflictReason::AlreadyOnScreen {
                                at: s.container_of(*one),
                            });
                        }
                        many => return Err(ConflictReason::Duplicated { copies: many.len() }),
                    }
                }
                let tile = tile.ok_or(ConflictReason::NotInLibrary)?;
                let ok = match tile {
                    Tile::Folder(_) => false,
                    Tile::Icon(icon) => kind != ItemKind::App || icon.is_library_app(),
                    _ => kind != ItemKind::App,
                };
                if !ok {
                    return Err(ConflictReason::NotAnApp);
                }
                if ItemKind::of(tile) != kind {
                    return Err(ConflictReason::KindChanged {
                        now: ItemKind::of(tile),
                    });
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

/// The item's place in the base, if it is the item the change means: on screen, not on a locked
/// page, the only item with its identity, and of the kind the change names.
fn present(known: &Known<'_>, item: &ItemId, kind: ItemKind) -> Result<Loc, ConflictReason> {
    let s = known.scratch;
    let Some(loc) = s.locate(item) else {
        let Some(id) = known_identity(known.intent, item) else {
            return Err(ConflictReason::ItemMissing);
        };
        return Err(match s.others(&id, item).as_slice() {
            [] => ConflictReason::ItemMissing,
            [one] => ConflictReason::ItemElsewhere {
                now: s.container_of(*one),
            },
            many => ConflictReason::Duplicated { copies: many.len() },
        });
    };
    if let Some(k) = s.lock_of(loc) {
        return Err(ConflictReason::Locked(k));
    }
    if let Some(id) = s.identity_at(loc) {
        let copies = s.others(&id, item).len();
        if copies > 0 {
            return Err(ConflictReason::Duplicated { copies: copies + 1 });
        }
    }
    let now = s.kind_at(loc);
    if now != kind {
        return Err(ConflictReason::KindChanged { now });
    }
    Ok(loc)
}

/// The identity of an item that may be off screen: a display id is one, and the list knows the
/// identity of the anonymous items it names.
pub(super) fn known_identity(intent: &Intent, item: &ItemId) -> Option<Identity> {
    Identity::of_id(item).or_else(|| intent.identity.get(item).cloned())
}

// ---- running the plan -------------------------------------------------------------------

/// An item on its way from its old place to its new one.
struct Pending {
    change: usize,
    to: Place,
    slot: Slot,
    /// A folder that a `FolderCreated` makes. It has no icon yet.
    made: bool,
    /// The container the item comes from. `None` for an item that was not on screen.
    source: Option<Container>,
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

/// The items that came into another container in this try, with the change that brought each.
/// An item that moved inside its container (a reorder) is not one: it adds nothing there.
type Arrivals = HashMap<ItemId, usize>;

impl Plan {
    fn run(&self, s: &mut Scratch, before: &Layout) -> Result<(Layout, Found), Retry> {
        let grid = before.grid();
        let mut pending = self.make(s);
        let mut found = self.take_out(s, &mut pending)?;
        let arrivals = place(s, pending)?;
        self.unpin_all(s, &mut found);
        let over = self.over_limits(s, grid, &arrivals);
        if !over.is_empty() {
            return Err(Retry::Drop(over));
        }
        self.finish_acts(s, grid, &mut found);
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
                        made: true,
                        source: None,
                    });
                }
                ActKind::Put { tile, to } => pending.push(Pending {
                    change: act.change,
                    to: *to,
                    slot: Slot::from_tile(tile.clone()),
                    made: false,
                    source: None,
                }),
                _ => {}
            }
        }
        pending
    }

    /// Take every moved item out, icons before folder tiles: a moved folder carries its icons,
    /// and an icon that leaves it must be found in it. Then shape the folders: pages that
    /// emptied go, and so do folders that no change puts an icon in (see
    /// [`Scratch::compact_folders`] and [`Scratch::drop_empty_folders`]). A moved folder that
    /// goes that way is a conflict of its move: it is not where the change puts it.
    fn take_out(&self, s: &mut Scratch, pending: &mut Vec<Pending>) -> Result<Found, Retry> {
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
                .ok_or_else(|| Retry::Drop(vec![(act.change, ConflictReason::ItemMissing)]))?;
            if let ActKind::Move { to, .. } = &act.kind {
                pending.push(Pending {
                    change: act.change,
                    to: *to,
                    slot,
                    made: false,
                    source: act.source,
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
        let mut found = Found::new();
        pending.retain(|p| {
            let gone = matches!(&p.slot, Slot::Folder(f) if f.icon_count() == 0 && !targeted.contains(&f.key));
            // A new folder with no icon is reported by `finish_acts`.
            if gone && !p.made {
                found.push((p.change, ConflictReason::FolderEmptied));
            }
            !gone
        });
        Ok(found)
    }

    /// Unpins run before the limits are checked: a pin that goes can only make room.
    fn unpin_all(&self, s: &mut Scratch, found: &mut Found) {
        for act in &self.acts {
            if let ActKind::Unpin { item, page, cell } = &act.kind
                && let Err(r) = unpin(s, item, *page, *cell)
            {
                found.push((act.change, r));
            }
        }
    }

    /// The changes to drop so that every dock, page and folder page that changed fits. Per
    /// container the items keep their slot order, and the ones that arrived are kept in that
    /// order while they fit: the first arrival that does not fit, and each after it that does
    /// not either, is dropped. A container that does not fit without its arrivals (first fit is
    /// not monotone: an item that leaves can break a page) drops the last change that took an
    /// item out of it. Only containers that changed are checked.
    fn over_limits(&self, s: &Scratch, grid: &Grid, arrivals: &Arrivals) -> Found {
        let mut out = Found::new();
        let arrived = |slot: &Slot| arrivals.get(&slot.id()).copied();
        if s.dock_dirty && s.dock.len() > usize::from(grid.dock_slots) {
            let e = LayoutError::DockOverCapacity {
                found: s.dock.len(),
                max: grid.dock_slots,
            };
            let excess = s.dock.len() - usize::from(grid.dock_slots);
            out.extend(
                s.dock
                    .iter()
                    .rev()
                    .filter_map(arrived)
                    .take(excess)
                    .map(|c| (c, ConflictReason::BreaksLimit(e.clone()))),
            );
        }
        let mut folders: Vec<&SFolder> = Vec::new();
        if s.dock_dirty {
            folders.extend(s.dock.iter().filter_map(Slot::folder));
        }
        for p in s.pages.iter().filter(|p| p.dirty && !p.locked()) {
            folders.extend(p.slots.iter().filter_map(Slot::folder));
            if let Err(error) = p.fits(grid, |_| true) {
                let e = LayoutError::PageDoesNotFit { page: p.key, error };
                out.extend(self.trim_page(p, grid, arrivals, &e));
            }
        }
        let max = usize::from(grid.folder_page_slots);
        for f in folders {
            for icons in f.pages.iter().filter(|icons| icons.len() > max) {
                let e = LayoutError::FolderPageOverCapacity {
                    folder: f.key,
                    found: icons.len(),
                    max: grid.folder_page_slots,
                };
                out.extend(
                    icons
                        .iter()
                        .rev()
                        .filter_map(|i| arrivals.get(&i.id).copied())
                        .take(icons.len() - max)
                        .map(|c| (c, ConflictReason::BreaksLimit(e.clone()))),
                );
            }
        }
        out
    }

    /// The changes to drop for a page that does not fit. See [`Plan::over_limits`].
    fn trim_page(&self, p: &SPage, grid: &Grid, arrivals: &Arrivals, e: &LayoutError) -> Found {
        let from: Vec<Option<usize>> = p
            .slots
            .iter()
            .map(|s| arrivals.get(&s.id()).copied())
            .collect();
        let reason = || ConflictReason::BreaksLimit(e.clone());
        if p.fits(grid, |i| from[i].is_none()).is_err() {
            let here = Container::Page(p.key);
            return self
                .acts
                .iter()
                .filter(|a| a.source == Some(here))
                .map(|a| a.change)
                .max()
                .map(|c| vec![(c, reason())])
                .unwrap_or_default();
        }
        let mut keep: Vec<bool> = from.iter().map(Option::is_none).collect();
        let mut out = Found::new();
        for (i, change) in from.iter().enumerate() {
            let Some(change) = change else { continue };
            keep[i] = true;
            if p.fits(grid, |j| keep[j]).is_err() {
                keep[i] = false;
                out.push((*change, reason()));
            }
        }
        out
    }

    /// The acts that run on the finished placement: renames, pins, and checks. Adds the
    /// conflicts they find to `found`. Pins that the page cannot place are not set: see
    /// [`trim_pins`].
    fn finish_acts(&self, s: &mut Scratch, grid: &Grid, found: &mut Found) {
        let mut pinned: HashMap<usize, Vec<NewPin>> = HashMap::new();
        for act in &self.acts {
            match &act.kind {
                ActKind::Rename { key, to } => match s.find_folder(*key) {
                    Some((top, fi)) => {
                        if let Some(f) = s.folder_mut(top, fi) {
                            f.name = to.clone();
                        }
                    }
                    None => found.push((act.change, ConflictReason::FolderEmptied)),
                },
                ActKind::Pin { item, page, cell } => match pin(s, item, *page, *cell) {
                    Ok(Some((pi, was))) => pinned.entry(pi).or_default().push(NewPin {
                        change: act.change,
                        item: item.clone(),
                        cell: *cell,
                        was,
                    }),
                    Ok(None) => {}
                    Err(r) => found.push((act.change, r)),
                },
                ActKind::MustBeGone { key } if icons_in(s, *key) > 0 => {
                    found.push((act.change, ConflictReason::FolderNotEmpty));
                }
                ActKind::NewFolder { key, .. } if icons_in(s, *key) == 0 => {
                    found.push((act.change, ConflictReason::FolderStaysEmpty));
                }
                _ => {}
            }
        }
        for (pi, pins) in pinned {
            found.extend(trim_pins(s.page_mut(pi), grid, pins));
        }
    }

    /// The change to drop for a layout that breaks a limit that [`Plan::over_limits`] does not
    /// check: the last one that put something where the limit broke.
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
            Some(i) => Retry::Drop(vec![(i, ConflictReason::BreaksLimit(e.clone()))]),
            None => Retry::Refuse(EditError::Invalid(e.clone())),
        }
    }
}

/// Put every item at its place, in an order that makes an index in a change a final index.
/// Every item that finds no place is dropped at once: such a target (a gone page or folder, a
/// folder page further on than the folder has) does not come back when other changes drop.
fn place(s: &mut Scratch, mut pending: Vec<Pending>) -> Result<Arrivals, Retry> {
    pending.sort_by_key(Pending::order);
    let mut arrivals = Arrivals::with_capacity(pending.len());
    let mut failed = Found::new();
    for p in pending {
        let to = p.to.container;
        let id = p.slot.id();
        if s.insert(p.slot, p.to).is_ok() {
            if p.source != Some(to) {
                arrivals.insert(id, p.change);
            }
            continue;
        }
        let reason = match to {
            Container::Page(k) => ConflictReason::NoSuchPage(k),
            Container::Folder { key, page } if s.find_folder(key).is_some() => {
                ConflictReason::NoSuchFolderPage { folder: key, page }
            }
            Container::Folder { key, .. } => ConflictReason::NoSuchFolder(key),
            Container::Dock => ConflictReason::CannotHold(ContainerKind::Dock),
        };
        failed.push((p.change, reason));
    }
    if failed.is_empty() {
        Ok(arrivals)
    } else {
        Err(Retry::Drop(failed))
    }
}

/// Icons in the folder, 0 when there is no such folder.
fn icons_in(s: &Scratch, key: FolderKey) -> usize {
    s.find_folder(key)
        .and_then(|(top, i)| s.folder(top, i))
        .map_or(0, SFolder::icon_count)
}

/// A pin that replay set, and the pin the item had before.
struct NewPin {
    change: usize,
    item: ItemId,
    cell: Cell,
    was: Option<Cell>,
}

impl NewPin {
    fn undo(&self, p: &mut SPage) {
        match self.was {
            Some(c) => p.pins.set(self.item.clone(), c),
            None => {
                p.pins.remove(&self.item);
            }
        }
    }
}

/// Set the pin. Returns the page and the pin the item had, or `None` when the pin is there
/// already. Whether the page still places is checked later, for all its new pins at once:
/// two pins can fit together and not one by one.
fn pin(
    s: &mut Scratch,
    item: &ItemId,
    page: PageKey,
    cell: Cell,
) -> Result<Option<(usize, Option<Cell>)>, ConflictReason> {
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
    let was = s.pages[pi].pins.get(item);
    if was == Some(cell) {
        return Ok(None);
    }
    s.page_mut(pi).pins.set(item.clone(), cell);
    Ok(Some((pi, was)))
}

/// Undo the new pins of a page that does not place with them, and return them as conflicts.
/// The last pins go first, until the page places. Then each of them comes back, in list
/// order, if the page still places with it: pins are kept while they fit.
fn trim_pins(p: &mut SPage, grid: &Grid, mut pins: Vec<NewPin>) -> Found {
    if p.fits(grid, |_| true).is_ok() {
        return Found::new();
    }
    pins.sort_by_key(|n| n.change);
    let mut off = Vec::new();
    while let Some(n) = pins.pop() {
        n.undo(p);
        off.push(n);
        if p.fits(grid, |_| true).is_ok() {
            break;
        }
    }
    let mut out = Found::new();
    for n in off.into_iter().rev() {
        p.pins.set(n.item.clone(), n.cell);
        if let Err(error) = p.fits(grid, |_| true) {
            n.undo(p);
            let page = p.key;
            out.push((
                n.change,
                ConflictReason::BreaksLimit(LayoutError::PageDoesNotFit { page, error }),
            ));
        }
    }
    out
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
