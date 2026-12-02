//! The change list: the diff from the phone's layout to the draft, one readable line each.
//!
//! The words come from `tidy-core` (`Change::headline` and `Change::origin`, the app's form of
//! `Change::describe`). This module adds what the list needs to draw: a kind for the glyph, and
//! the item a line is about.

use tidy_core::{Change, Conflict, ItemId, Layout, Names, diff};

use crate::engine::AppNames;
use crate::labels::each_item;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    /// An item changed container or page.
    Move,
    /// An item moved inside its container.
    Reorder,
    /// An app went to, or came from, the App Library.
    Library,
    Folder,
    Page,
    Pin,
    /// Anything tidy cannot show in detail.
    Other,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ChangeLine {
    pub kind: ChangeKind,
    /// The sentence, with names quoted by `headline`.
    pub text: String,
    /// Where the change starts, for the caption: `From position 7 on Page 1`.
    pub detail: Option<String>,
    /// The item the change is about, when there is one.
    pub item: Option<ItemId>,
}

fn kind_of(change: &Change) -> (ChangeKind, Option<ItemId>) {
    match change {
        Change::Moved { item, .. } => (ChangeKind::Move, Some(item.clone())),
        Change::Reordered { item, .. } => (ChangeKind::Reorder, Some(item.clone())),
        Change::ToLibrary { item, .. } | Change::FromLibrary { item, .. } => {
            (ChangeKind::Library, Some(item.clone()))
        }
        Change::Removed { item, .. } | Change::Added { item, .. } | Change::Edited { item, .. } => {
            (ChangeKind::Other, Some(item.clone()))
        }
        Change::FolderCreated { key, .. }
        | Change::FolderRenamed { key, .. }
        | Change::FolderEdited { key, .. }
        | Change::FolderDissolved { key, .. } => (ChangeKind::Folder, Some(ItemId::Folder(*key))),
        Change::PageCount { .. } | Change::PageAdded { .. } | Change::PageEdited { .. } => {
            (ChangeKind::Page, None)
        }
        Change::Pinned { item, .. } | Change::Unpinned { item, .. } => {
            (ChangeKind::Pin, Some(item.clone()))
        }
        Change::DockEdited => (ChangeKind::Other, None),
    }
}

/// The sentence is private text (G17): `Debug` shows its length.
impl std::fmt::Debug for ChangeLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeLine")
            .field("kind", &self.kind)
            .field("text", &format_args!("<{} bytes>", self.text.len()))
            .field(
                "detail",
                &format_args!("<{} bytes>", self.detail.as_ref().map_or(0, String::len)),
            )
            .field("item", &self.item)
            .finish()
    }
}

/// Page numbers, folder names and app labels of `base` and `draft`, for `describe`.
#[must_use]
pub fn names(base: &Layout, draft: &Layout, names: &AppNames) -> Names {
    let mut n = Names::for_layouts(base, draft);
    for layout in [base, draft] {
        each_item(layout, names, |id, label| {
            n = std::mem::take(&mut n).with_label(id, label);
        });
    }
    n
}

/// Edits a reread could not keep, one line each, in the words of the change list.
#[must_use]
pub fn lost(base: &Layout, draft: &Layout, app_names: &AppNames, lost: &[Conflict]) -> Vec<String> {
    if lost.is_empty() {
        return Vec::new();
    }
    let n = names(base, draft, app_names);
    lost.iter().map(|c| c.headline(&n)).collect()
}

/// The lines for `base` to `draft`, in the order `diff` gives.
#[must_use]
pub fn lines(base: &Layout, draft: &Layout, app_names: &AppNames) -> Vec<ChangeLine> {
    let set = diff(base, draft);
    if set.is_empty() {
        return Vec::new();
    }
    let n = names(base, draft, app_names);
    set.iter()
        .map(|c| {
            let (kind, item) = kind_of(c);
            ChangeLine {
                kind,
                text: c.headline(&n),
                detail: c.origin(&n),
                item,
            }
        })
        .collect()
}
