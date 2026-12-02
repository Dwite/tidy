//! What each item is called on screen. Names are private text (G17): this is the one place the
//! app turns them into strings for people.

use tidy_core::{DockTile, Folder, FolderName, ItemId, Layout, Tile, Widget, WidgetBody};

use crate::engine::AppNames;

/// The key of an item for the element tree and for art: stable across a session.
#[must_use]
pub fn item_key(id: &ItemId) -> String {
    match id {
        ItemId::Display(d) => d.as_str().to_owned(),
        ItemId::Folder(k) => format!("folder-{}", k.get()),
        ItemId::Anon(a) => {
            let b = a.as_bytes();
            format!(
                "anon-{:02x}{:02x}{:02x}{:02x}-{}",
                b[0],
                b[1],
                b[2],
                b[3],
                a.occurrence()
            )
        }
    }
}

#[must_use]
pub fn icon_label(names: &AppNames, icon: &tidy_core::Icon) -> String {
    let id = match icon.id() {
        ItemId::Display(d) => Some(d.as_str()),
        _ => None,
    };
    if let Some(name) = id.and_then(|id| names.get(id)) {
        return name.reveal().to_owned();
    }
    icon.raw()
        .get_str("displayName")
        .map(str::to_owned)
        .or_else(|| id.map(str::to_owned))
        .unwrap_or_else(|| "App".to_owned())
}

#[must_use]
pub fn folder_label(folder: &Folder) -> String {
    let name = match folder.name() {
        FolderName::Custom(name)
        | FolderName::Default {
            default_display_name: Some(name),
        } => name.reveal(),
        FolderName::Default { .. } => "",
    };
    if name.is_empty() { "Folder" } else { name }.to_owned()
}

#[must_use]
pub fn widget_label(names: &AppNames, widget: &Widget) -> String {
    if matches!(widget.body(), WidgetBody::Stack { .. }) {
        return "Widget Stack".to_owned();
    }
    let container = widget.raw().get_str("containerBundleIdentifier");
    container
        .and_then(|c| names.get(c))
        .map_or_else(|| "Widget".to_owned(), |n| format!("{} widget", n.reveal()))
}

#[must_use]
pub fn tile_label(names: &AppNames, tile: &Tile) -> String {
    match tile {
        Tile::Icon(i) => icon_label(names, i),
        Tile::Folder(f) => folder_label(f),
        Tile::Widget(w) => widget_label(names, w),
        Tile::Opaque(_) => "Suggestions".to_owned(),
    }
}

#[must_use]
pub fn dock_label(names: &AppNames, tile: &DockTile) -> String {
    match tile {
        DockTile::Icon(i) => icon_label(names, i),
        DockTile::Folder(f) => folder_label(f),
    }
}

/// Every item of a layout with its label: dock, pages and folder icons.
pub fn each_item(layout: &Layout, names: &AppNames, mut f: impl FnMut(ItemId, String)) {
    let folder = |folder: &Folder, f: &mut dyn FnMut(ItemId, String)| {
        f(folder.id(), folder_label(folder));
        for icon in folder.icons() {
            f(icon.id().clone(), icon_label(names, icon));
        }
    };
    for tile in layout.dock() {
        match tile {
            DockTile::Icon(i) => f(i.id().clone(), icon_label(names, i)),
            DockTile::Folder(fo) => folder(fo, &mut f),
        }
    }
    for page in layout.pages() {
        for tile in page.tiles() {
            match tile {
                Tile::Folder(fo) => folder(fo, &mut f),
                other => f(other.id(), tile_label(names, other)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_stable_text() {
        let id = ItemId::Display(tidy_core::DisplayId::parse("app.tidy.demo.notes-2").unwrap());
        assert_eq!(item_key(&id), "app.tidy.demo.notes-2");
    }
}
