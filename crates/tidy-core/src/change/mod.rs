//! The change list between two layouts (O§3): [`diff`], [`replay`] and [`ChangeSet::describe`].
//!
//! [`diff`] says what changed from a layout `before` to a layout `after`. It matches items by
//! identity, so an icon with the same [`ItemId`] on both sides is a move, never a remove and an
//! add. Inside one container it keeps the longest increasing subsequence of the items in place,
//! so inserting one icon reports one icon, not every icon behind it.
//!
//! [`replay`] keeps the user's edits when the phone changed after the read. It is a three-way
//! merge of whole parts of the layout (the dock, each page, each folder, the page list): a part
//! only the user changed comes from the draft, any other part from the new read, and a part both
//! changed is a [`Conflict`]. Conflicts name the changes of `diff(base, draft)` that touch the
//! part.
//!
//! [`ChangeSet::describe`] renders the list as text for a person or a model. Labels, folder names
//! and web clip URLs are untrusted data (G17): the text quotes and escapes them, and a label
//! cannot add a line or end a quote.
//!
//! Places in a change are indices in the container as it stands in the layout the change names:
//! `from` is a place in `before`, `to` is a place in `after`.
//!
//! Not compared by `diff`: item content (two items with one id are the same item), a folder's
//! raw dictionary, and the order of the pages that exist on both sides (edits never reorder
//! pages).

mod describe;
mod diff;
mod replay;

#[cfg(test)]
mod golden;

use crate::edit::{Container, Place};
use crate::id::{Cell, FolderKey, ItemId, PageKey};
use crate::item::{FolderName, Icon, IconKind, Tile, WidgetBody};

pub use describe::{Names, UNTRUSTED_NOTICE};
pub use diff::diff;
pub use replay::{Conflict, ConflictReason, Part, Replayed, replay};

/// What an item is. A widget and an app may share a display id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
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
    /// The page count changed. A summary for people. See `PageAdded`.
    PageCount { from: u8, to: u8 },
    /// A page that `before` has no page for. `index` is its position among the pages of `after`.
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
/// same two layouts always give the same list. Only [`diff`] makes one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSet {
    changes: Vec<Change>,
}

impl ChangeSet {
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
