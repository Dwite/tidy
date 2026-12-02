//! The change list: the diff from the phone's layout to the draft, one readable line each.
//!
//! The words come from `tidy-core` (`Change::headline` and `Change::origin`, the app's form of
//! `Change::describe`). This module adds what the list needs to draw: a kind for the glyph, and
//! the item a line is about.

use tidy_core::{Change, Conflict, DockTile, ItemId, Layout, Names, RawDict, Tile, diff};

use crate::engine::AppNames;
use crate::labels::{dock_label, each_item, folder_label, icon_label, tile_label};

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

/// Items both layouts hold whose own keys differ, one line each, in `base`'s order: what the
/// canonical form leaves out (an app's `bundleVersion`, say) and a readback still counts.
/// `iconModDate` is left out (no read compares it), and so is a folder's `iconLists` (its
/// items are compared one by one).
#[must_use]
pub fn details(base: &Layout, approved: &Layout, app_names: &AppNames) -> Vec<String> {
    let want: std::collections::HashMap<ItemId, &RawDict> = item_dicts(approved, app_names)
        .into_iter()
        .map(|(id, _, d)| (id, d))
        .collect();
    let mut out = Vec::new();
    for (id, label, now) in item_dicts(base, app_names) {
        let Some(want) = want.get(&id) else { continue };
        let (now, want) = (now.as_dictionary(), want.as_dictionary());
        let keys: Vec<&str> = now
            .keys()
            .chain(want.keys())
            .map(String::as_str)
            .filter(|k| !matches!(*k, "iconModDate" | "iconLists"))
            .filter(|k| now.get(k) != want.get(k))
            .collect();
        let mut what: Vec<&str> = keys.into_iter().map(detail_name).collect();
        what.sort_unstable();
        what.dedup();
        if !what.is_empty() {
            out.push(format!(
                "{} {} changed.",
                possessive(&label),
                what.join(" and ")
            ));
        }
    }
    out
}

/// A key of an item, as a person names what it holds.
fn detail_name(key: &str) -> &'static str {
    match key {
        "bundleVersion" => "app version",
        "displayName" | "defaultDisplayName" => "name",
        "gridSize" => "widget size",
        _ => "other details",
    }
}

/// `Calls’` for `Calls`, `Notes 2’s` for `Notes 2`.
fn possessive(label: &str) -> String {
    if label.ends_with('s') {
        format!("{label}’")
    } else {
        format!("{label}’s")
    }
}

/// Every item of `l` with its label and its own keys: dock, pages, folders and their icons.
fn item_dicts<'a>(l: &'a Layout, names: &AppNames) -> Vec<(ItemId, String, &'a RawDict)> {
    let mut out = Vec::new();
    let folder = |f: &'a tidy_core::Folder, out: &mut Vec<(ItemId, String, &'a RawDict)>| {
        out.push((f.id(), folder_label(f), f.rest()));
        for i in f.icons() {
            out.push((i.id().clone(), icon_label(names, i), i.raw()));
        }
    };
    for t in l.dock() {
        match t {
            DockTile::Icon(i) => out.push((i.id().clone(), dock_label(names, t), i.raw())),
            DockTile::Folder(f) => folder(f, &mut out),
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            let raw = match t {
                Tile::Folder(f) => {
                    folder(f, &mut out);
                    continue;
                }
                Tile::Icon(i) => i.raw(),
                Tile::Widget(w) => w.raw(),
                Tile::Opaque(o) => o.raw(),
            };
            out.push((t.id(), tile_label(names, t), raw));
        }
    }
    out
}
