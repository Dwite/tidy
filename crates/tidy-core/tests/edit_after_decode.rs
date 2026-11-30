//! Edits on decoded layouts that hold items outside the model. A page or folder that decode
//! cannot type must survive every edit elsewhere, unchanged (O§13 invariant 4).

mod common;

use std::sync::Arc;

use tidy_core::{
    Cell, Container, DecodeNote, DisplayId, Grid, ItemId, KeyAlloc, Layout, NoteSite, PageLock,
    Place, ReadOnly, Tile, decode,
};

use common::xml_reply;

fn app(n: u32) -> String {
    format!(
        "<dict><key>bundleIdentifier</key><string>com.example.app{n}</string>\
         <key>displayIdentifier</key><string>com.example.app{n}</string></dict>"
    )
}

fn id(n: u32) -> ItemId {
    ItemId::Display(DisplayId::parse(&format!("com.example.app{n}")).unwrap())
}

/// A folder with the given `iconLists` body.
fn folder(lists: &str) -> String {
    format!(
        "<dict><key>displayName</key><string>F</string>\
         <key>listType</key><string>folder</string>\
         <key>iconLists</key><array>{lists}</array></dict>"
    )
}

/// Decode a list-form reply: the dock, then one entry per page.
fn decoded(dock: &str, pages: &[String]) -> (Layout, Vec<DecodeNote>, KeyAlloc) {
    let pages = pages.join("</array><array>");
    let body = format!("<array><array>{dock}</array><array>{pages}</array></array>");
    let mut keys = KeyAlloc::new();
    let (l, notes) = decode(
        &xml_reply(&body),
        Arc::new(Grid::default()),
        None,
        &mut keys,
    )
    .unwrap();
    (l, notes, keys)
}

fn cell(n: u8) -> Cell {
    Cell::new(n).unwrap()
}

/// Page 0 holds two apps. Page 1 holds only a bare string, so it has no typed tile.
fn with_bare_string_page() -> (Layout, KeyAlloc) {
    let (l, _, keys) = decoded("", &[app(1) + &app(2), "<string>x</string>".to_owned()]);
    assert_eq!(l.pages().len(), 2);
    assert_eq!(l.pages()[1].lock(), Some(&PageLock::DoesNotFitModel));
    assert_eq!(l.pages()[1].tiles(), &[]);
    (l, keys)
}

#[test]
fn a_bare_string_page_survives_a_pin_on_another_page() {
    let (l, _) = with_bare_string_page();
    let out = l.pin(&id(1), cell(5)).unwrap();
    assert_eq!(out.pages().len(), 2);
    assert!(Arc::ptr_eq(&l.pages()[1], &out.pages()[1]));
}

#[test]
fn a_bare_string_page_survives_a_move_to_a_new_page() {
    let (l, mut keys) = with_bare_string_page();
    let out = l.move_to_new_page(&id(1), 0, &mut keys).unwrap();
    assert_eq!(out.pages().len(), 3);
    assert!(Arc::ptr_eq(&l.pages()[1], &out.pages()[2]));
}

#[test]
fn a_page_folder_without_pages_locks_its_page() {
    let (l, notes, _) = decoded("", &[app(1) + &folder(""), app(2)]);
    assert_eq!(l.read_only(), None);
    assert_eq!(l.pages()[0].lock(), Some(&PageLock::DoesNotFitModel));
    assert!(notes.contains(&DecodeNote::FolderWithoutPages(NoteSite::Page(0))));
    let out = l.pin(&id(2), cell(3)).unwrap();
    assert!(Arc::ptr_eq(&l.pages()[0], &out.pages()[0]));
}

#[test]
fn a_dock_folder_without_pages_makes_the_layout_view_only() {
    let (l, notes, _) = decoded(&folder(""), &[app(2)]);
    assert_eq!(l.read_only(), Some(&ReadOnly::DockDoesNotFitModel));
    assert!(notes.contains(&DecodeNote::FolderWithoutPages(NoteSite::Dock)));
}

#[test]
fn moving_a_folders_only_icon_beside_a_folder_without_pages_keeps_invariant_4() {
    let folded = folder(&format!("<array>{}</array>", app(1)));
    let (l, _, _) = decoded("", &[folded, app(2) + &folder("")]);
    let Tile::Folder(f) = &l.pages()[0].tiles()[0] else {
        panic!("page 0 starts with a folder");
    };
    let key = f.key();
    let to = |page, index| Place {
        container: Container::Folder { key, page },
        index,
    };
    let out = l.move_item(&id(1), to(0, 0)).unwrap();
    let rebuilt = Layout::new(
        out.grid().clone(),
        Arc::new(out.dock().to_vec()),
        out.pages().to_vec(),
    );
    assert_eq!(rebuilt.as_ref(), Ok(&out));
    assert!(l.move_item(&id(1), to(255, 255)).is_err());
    assert!(Arc::ptr_eq(&l.pages()[1], &out.pages()[1]));
}
