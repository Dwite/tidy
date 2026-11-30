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
//! [`Conflict`] with a reason. Replay never moves an item to a place the change did not name.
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
mod replay;
mod scratch;

#[cfg(test)]
mod golden;

use crate::edit::{Container, Place};
use crate::id::{Cell, FolderKey, ItemId, PageKey};
use crate::item::FolderName;

pub use describe::{Names, UNTRUSTED_NOTICE};
pub use diff::diff;
pub use replay::{Conflict, ConflictReason, Library, Replayed, replay};

/// One difference between two layouts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The item changed container: the dock, a page, or a page of a folder.
    Moved {
        item: ItemId,
        from: Place,
        to: Place,
    },
    /// The item stayed in its container and moved inside it. Only items that left the longest
    /// increasing subsequence of the container are reported.
    Reordered {
        item: ItemId,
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
    Removed { item: ItemId, from: Place },
    /// An item that is not an app came into the layout.
    Added { item: ItemId, to: Place },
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSet {
    changes: Vec<Change>,
}

impl ChangeSet {
    /// A list in the given order. Nothing is sorted or checked.
    pub fn from_changes(changes: Vec<Change>) -> Self {
        Self { changes }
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
