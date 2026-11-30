//! The change list between two layouts (O§3): [`diff`], [`replay`] and [`ChangeSet::describe`].
//!
//! [`diff`] says what changed from a layout `before` to a layout `after`. It matches items by
//! identity, so an icon with the same [`ItemId`] on both sides is a move, never a remove and an
//! add. Inside one container it keeps the longest increasing subsequence of the items in place,
//! so inserting one icon reports one icon, not every icon behind it.
//!
//! [`replay`] applies a change list to a base. The base may be the layout the list came from, or
//! a different one: after a re-read the phone is the new base, and the user's edits are the list
//! `diff(old base, draft)`. A change that no longer applies is not applied. It comes back as a
//! [`Conflict`] with a reason. Each change states what it expects to find (the item, its kind)
//! and where its item must end. Replay checks both on the base and on its own result, so it never
//! moves an item to a place the change did not name, and never takes, duplicates or loses an
//! item a change did not mean.
//!
//! [`ChangeSet::describe`] renders the list as text for a person or a model. Labels, folder names
//! and web clip URLs are untrusted data (G17): the text quotes and escapes them, and a label
//! cannot add a line or end a quote.
//!
//! Places in a change are indices in the container as it stands in the layout the change names:
//! `from` is a place in `before`, `to` is a place in `after`. Replay inserts in ascending order
//! per container, so a `to` index is the final index.
//!
//! Not compared: item content (two items with one id are the same item), a folder's raw
//! dictionary, and the order of the pages that exist on both sides (edits never reorder pages).

mod describe;
mod diff;
mod post;
mod replay;
mod scratch;

#[cfg(test)]
mod golden;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::edit::{Container, Place};
use crate::id::{Cell, FolderKey, ItemId, PageKey};
use crate::item::{FolderName, Icon, IconKind, Tile, WidgetBody};

pub use describe::{Names, UNTRUSTED_NOTICE};
pub use diff::diff;
pub use replay::{Conflict, ConflictReason, Library, Replayed, replay};

/// What an item is. A change names the kind of its item, and replay applies the change only to
/// an item of that kind: a widget and an app may share a display id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ItemKind {
    /// An app or an offloaded app.
    App,
    WebClip,
    WebApp,
    /// An icon tidy does not know ([`IconKind::Unknown`]).
    OtherIcon,
    Widget,
    Stack,
    Opaque,
    Folder,
}

impl ItemKind {
    pub fn of(tile: &Tile) -> Self {
        match tile {
            Tile::Icon(i) => Self::of_icon(i),
            Tile::Folder(_) => Self::Folder,
            Tile::Widget(w) => match w.body() {
                WidgetBody::Single { .. } => Self::Widget,
                WidgetBody::Stack { .. } => Self::Stack,
            },
            Tile::Opaque(_) => Self::Opaque,
        }
    }

    pub fn of_icon(icon: &Icon) -> Self {
        match icon.kind() {
            IconKind::App { .. } | IconKind::Offloaded => Self::App,
            IconKind::WebClip => Self::WebClip,
            IconKind::WebApp { .. } => Self::WebApp,
            IconKind::Unknown => Self::OtherIcon,
        }
    }
}

/// One difference between two layouts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The item changed container: the dock, a page, or a page of a folder.
    Moved {
        item: ItemId,
        kind: ItemKind,
        from: Place,
        to: Place,
    },
    /// The item stayed in its container and moved inside it. Only items that left the longest
    /// increasing subsequence of the container are reported.
    Reordered {
        item: ItemId,
        kind: ItemKind,
        within: Container,
        from: u8,
        to: u8,
    },
    /// An app left the screen. It is in the App Library now.
    ToLibrary { item: ItemId, from: Place },
    /// An app came from the App Library.
    FromLibrary { item: ItemId, to: Place },
    /// An item that is not an app left the layout: a widget, a web clip. Validation refuses
    /// web clips (C2).
    Removed {
        item: ItemId,
        kind: ItemKind,
        from: Place,
    },
    /// An item that is not an app came into the layout.
    Added {
        item: ItemId,
        kind: ItemKind,
        to: Place,
    },
    FolderCreated {
        key: FolderKey,
        name: FolderName,
        at: Place,
    },
    FolderRenamed {
        key: FolderKey,
        from: FolderName,
        to: FolderName,
    },
    /// The folder is gone. Its icons are in `Moved` changes.
    FolderDissolved { key: FolderKey, from: Place },
    /// The page count changed. A summary for people: replay ignores it. See `PageAdded`.
    PageCount { from: u8, to: u8 },
    /// A page that `before` has no page for. `index` is its position among the pages of `after`.
    /// Replay creates the page when it is put at `index`; a page that ends empty is dropped.
    /// A page that `after` has no page for needs no change: it was emptied by the moves.
    PageAdded { key: PageKey, index: u8 },
    Pinned {
        item: ItemId,
        page: PageKey,
        cell: Cell,
    },
    Unpinned {
        item: ItemId,
        page: PageKey,
        cell: Cell,
    },
}

/// The changes between two layouts, in reading order: the page count and new pages, then the
/// dock, the pages in order and their folders, then renames and pins. The order is stable: the
/// same two layouts always give the same list. [`replay`] does not depend on the order.
///
/// A list from [`diff`] also keeps what the target layout shows around each change, so that replay can check its result against the target and not only against
/// the indices in the changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSet {
    changes: Vec<Change>,
    intent: Intent,
}

/// Two changes of one list compete: [`ChangeSet::from_changes`] refuses the list.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChangeSetError {
    #[error("two changes move, add or remove item {0:?}")]
    SameItem(ItemId),
    #[error("two changes put an item at {0:?}")]
    SamePlace(Place),
    #[error("two changes make, rename or dissolve folder {0:?}")]
    SameFolder(FolderKey),
    #[error("two changes add page {0:?}, or add a page at one index")]
    SamePage(PageKey),
    #[error("two changes pin or unpin item {0:?}, or pin two items to one cell")]
    SamePin(ItemId),
}

impl ChangeSet {
    /// A list in the given order. Nothing is sorted. Two changes that compete are refused: two
    /// changes of one item, two items for one place, two changes of one folder or page, two
    /// pins of one item or of one cell.
    ///
    /// The list has no target layout: replay checks each change only against its own fields. A
    /// folder page is then the page with that index in the result, whatever it holds.
    pub fn from_changes(changes: Vec<Change>) -> Result<Self, ChangeSetError> {
        check(&changes)?;
        Ok(Self {
            changes,
            intent: Intent::default(),
        })
    }

    /// The changes for which `keep` holds, with what the list knows of the target. A part of a
    /// valid list is valid.
    #[must_use]
    pub fn select(&self, mut keep: impl FnMut(&Change) -> bool) -> Self {
        Self {
            changes: self.changes.iter().filter(|c| keep(c)).cloned().collect(),
            intent: self.intent.clone(),
        }
    }

    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    pub fn len(&self) -> usize {
        self.changes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Change> {
        self.changes.iter()
    }

    pub(crate) fn intent(&self) -> &Intent {
        &self.intent
    }
}

/// What [`diff`] saw in the target layout around its changes. Replay compares its result with
/// it: an item that lands at the index a change names but beside other items than in the
/// target is not where the change meant.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Intent {
    /// The identity of each item with an anonymous id that a change names. An anonymous id says
    /// nothing about the item once it is off screen; this says what the phone showed.
    pub(crate) identity: HashMap<ItemId, Identity>,
    /// The pages of each folder that a change puts an icon in, as the target has them.
    pub(crate) folders: HashMap<FolderKey, Vec<Vec<ItemId>>>,
    /// The order of the pages of the target, when a change adds a page.
    pub(crate) pages: Vec<PageKey>,
}

/// What the phone shows an item as: its display id, or, for an item that has none, the content
/// hash of its dictionary. Two items with one identity are copies of one thing to a person, and
/// an anonymous id cannot tell which copy a change meant.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Identity {
    Shown(Arc<str>),
    Content([u8; 12]),
}

impl Identity {
    /// The identity that an id alone gives: a display id is unique on screen.
    pub(crate) fn of_id(id: &ItemId) -> Option<Self> {
        match id {
            ItemId::Display(d) => Some(Self::Shown(Arc::from(d.as_str()))),
            ItemId::Folder(_) | ItemId::Anon(_) => None,
        }
    }
}

/// The item a change moves, adds or removes, and the place it puts the item at.
pub(crate) fn subject(c: &Change) -> Option<(&ItemId, Option<Place>)> {
    match c {
        Change::Moved { item, to, .. }
        | Change::FromLibrary { item, to }
        | Change::Added { item, to, .. } => Some((item, Some(*to))),
        Change::Reordered {
            item, within, to, ..
        } => Some((
            item,
            Some(Place {
                container: *within,
                index: *to,
            }),
        )),
        Change::ToLibrary { item, .. } | Change::Removed { item, .. } => Some((item, None)),
        _ => None,
    }
}

fn check(changes: &[Change]) -> Result<(), ChangeSetError> {
    let mut items = HashSet::new();
    let mut places = HashSet::new();
    let mut folders = HashSet::new();
    let mut pages = HashSet::new();
    let mut page_at = HashSet::new();
    let mut pinned = HashSet::new();
    let mut cells = HashSet::new();
    for c in changes {
        if let Some((item, to)) = subject(c) {
            if !items.insert(item) {
                return Err(ChangeSetError::SameItem(item.clone()));
            }
            if let Some(to) = to
                && !places.insert(to)
            {
                return Err(ChangeSetError::SamePlace(to));
            }
        }
        match c {
            Change::FolderCreated { key, at, .. } => {
                if !folders.insert(*key) {
                    return Err(ChangeSetError::SameFolder(*key));
                }
                if !places.insert(*at) {
                    return Err(ChangeSetError::SamePlace(*at));
                }
            }
            Change::FolderRenamed { key, .. } | Change::FolderDissolved { key, .. } => {
                if !folders.insert(*key) {
                    return Err(ChangeSetError::SameFolder(*key));
                }
            }
            Change::PageAdded { key, index } => {
                if !pages.insert(*key) || !page_at.insert(*index) {
                    return Err(ChangeSetError::SamePage(*key));
                }
            }
            Change::Pinned { item, page, cell } => {
                if !pinned.insert(item) || !cells.insert((*page, *cell)) {
                    return Err(ChangeSetError::SamePin(item.clone()));
                }
            }
            Change::Unpinned { item, .. } if !pinned.insert(item) => {
                return Err(ChangeSetError::SamePin(item.clone()));
            }
            _ => {}
        }
    }
    Ok(())
}

impl<'a> IntoIterator for &'a ChangeSet {
    type Item = &'a Change;
    type IntoIter = std::slice::Iter<'a, Change>;

    fn into_iter(self) -> Self::IntoIter {
        self.changes.iter()
    }
}

/// An index or a count as `u8`. Pages and the dock are far under 255 entries; a locked page that
/// is not may report 255 for every index past it.
pub(crate) fn small(n: usize) -> u8 {
    u8::try_from(n).unwrap_or(u8::MAX)
}
