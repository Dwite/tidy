//! G5 across one session: a page or folder key is handed out once. Undo, delete and re-read
//! never bring a removed key back on other content, so an orphaned annotation stays orphaned.

mod common;

use std::sync::Arc;

use tidy_core::{Container, DisplayId, FolderKey, Grid, ItemId, PageKey, Place, Session};

use common::{folders, xml_reply};

fn app(i: &str) -> String {
    format!(
        "<dict><key>bundleIdentifier</key><string>com.example.{i}</string>\
         <key>displayIdentifier</key><string>com.example.{i}</string></dict>"
    )
}

/// A reply with an empty dock and one page per entry, each a list of app names.
fn state(pages: &[&[&str]]) -> String {
    let mut out = String::from("<array><array/>");
    for p in pages {
        out.push_str("<array>");
        out.extend(p.iter().map(|a| app(a)));
        out.push_str("</array>");
    }
    out + "</array>"
}

fn id(s: &str) -> ItemId {
    ItemId::Display(DisplayId::parse(&format!("com.example.{s}")).unwrap())
}

fn open(pages: &[&[&str]]) -> Session {
    Session::read(
        &xml_reply(&state(pages)),
        Arc::new(Grid::default()),
        &tidy_core::Looks::new(),
    )
    .unwrap()
    .0
}

fn reread(s: &mut Session, pages: &[&[&str]]) {
    s.reread(&xml_reply(&state(pages)), Arc::new(Grid::default()))
        .unwrap();
}

fn page_keys(s: &Session) -> Vec<PageKey> {
    s.layout().pages().iter().map(|p| p.key()).collect()
}

fn folder_keys(s: &Session) -> Vec<FolderKey> {
    folders(s.layout()).iter().map(|f| f.key()).collect()
}

#[test]
fn a_new_page_after_undo_does_not_take_the_undone_page_key() {
    let mut s = open(&[&["a", "b"], &["c", "d"]]);
    s.move_to_new_page(&id("a"), 2).unwrap();
    let undone = page_keys(&s)[2];
    assert!(s.undo());
    s.move_to_new_page(&id("c"), 2).unwrap();
    assert_ne!(page_keys(&s)[2], undone);
}

#[test]
fn a_page_from_the_library_after_undo_does_not_take_the_undone_page_key() {
    let mut s = open(&[&["a", "b"], &["c", "d"]]);
    let icon = s.to_library(&id("a")).unwrap();
    s.from_library_to_new_page(icon.clone(), 2).unwrap();
    let undone = page_keys(&s)[2];
    assert!(s.undo());
    s.move_to_new_page(&id("c"), 2).unwrap();
    assert_ne!(page_keys(&s)[2], undone);
}

#[test]
fn a_new_folder_after_undo_does_not_take_the_undone_folder_key() {
    let mut s = open(&[&["a", "b", "c", "d"]]);
    s.create_folder(&id("a"), &id("b"), "One").unwrap();
    let undone = folder_keys(&s);
    assert_eq!(undone.len(), 1);
    assert!(s.undo());
    s.create_folder(&id("c"), &id("d"), "Two").unwrap();
    assert_eq!(folder_keys(&s).len(), 1);
    assert_ne!(folder_keys(&s), undone);
}

#[test]
fn a_reread_after_a_page_is_deleted_does_not_recycle_its_key() {
    let mut s = open(&[&["a", "b"], &["c", "d"], &["e"]]);
    let gone = page_keys(&s)[2];
    s.to_library(&id("e")).unwrap();
    assert_eq!(page_keys(&s).len(), 2);
    // The phone now has unrelated content on a third page.
    reread(&mut s, &[&["a", "b"], &["c", "d"], &["x", "y"]]);
    let keys = page_keys(&s);
    assert_eq!(keys.len(), 3);
    assert!(!keys.contains(&gone), "page key {gone:?} came back");
}

#[test]
fn a_reread_after_a_folder_is_dissolved_does_not_recycle_its_key() {
    let mut s = open(&[&["a", "b", "c", "d"]]);
    s.create_folder(&id("a"), &id("b"), "One").unwrap();
    let gone = folder_keys(&s)[0];
    s.dissolve_folder(gone).unwrap();
    // The phone has an unrelated folder.
    let folder = "<dict><key>listType</key><string>folder</string>\
         <key>displayName</key><string>Other</string>\
         <key>iconLists</key><array><array>"
        .to_owned()
        + &app("x")
        + &app("y")
        + "</array></array></dict>";
    let body = format!("<array><array/><array>{folder}{}</array></array>", app("c"));
    s.reread(&xml_reply(&body), Arc::new(Grid::default()))
        .unwrap();
    assert_eq!(folder_keys(&s).len(), 1);
    assert_ne!(folder_keys(&s)[0], gone);
}

#[test]
fn a_reread_clears_undo_and_redo() {
    let mut s = open(&[&["a", "b"], &["c"]]);
    s.move_to_new_page(&id("a"), 0).unwrap();
    s.move_to_new_page(&id("b"), 0).unwrap();
    assert!(s.undo());
    assert!(s.can_undo() && s.can_redo());
    reread(&mut s, &[&["a", "b"], &["c"]]);
    assert!(!s.can_undo() && !s.can_redo());
}

#[test]
fn a_failed_reread_changes_nothing() {
    let mut s = open(&[&["a", "b"], &["c"]]);
    s.move_to_new_page(&id("a"), 0).unwrap();
    let before = s.layout().clone();
    let envelope = "<dict><key>Error</key><string>Nope</string></dict>";
    assert!(
        s.reread(&xml_reply(envelope), Arc::new(Grid::default()))
            .is_err()
    );
    assert_eq!(s.layout(), &before);
    assert!(s.can_undo());
}

fn to(container: Container) -> Place {
    Place {
        container,
        index: 0,
    }
}

/// Swap the contents of the first two pages in the draft, one icon at a time, so neither page
/// ever empties.
fn swap_first_two_pages(s: &mut Session, p0: &[&str], p1: &[&str]) {
    let [k0, k1] = [page_keys(s)[0], page_keys(s)[1]];
    for (a, b) in p0.iter().zip(p1) {
        s.move_item(&id(a), to(Container::Page(k1))).unwrap();
        s.move_item(&id(b), to(Container::Page(k0))).unwrap();
    }
}

#[test]
fn a_reread_after_draft_edits_matches_pages_against_the_phone_not_the_draft() {
    let (p0, p1): (&[&str], &[&str]) = (&["a", "b", "c", "d"], &["e", "f", "g", "h"]);
    let mut s = open(&[p0, p1]);
    let base = page_keys(&s);
    swap_first_two_pages(&mut s, p0, p1);
    // The draft page with key 0 now holds e..h, and key 1 holds a..d.
    assert_eq!(page_keys(&s), base);
    // The phone never took the draft: the reply is byte-identical to the first read.
    reread(&mut s, &[p0, p1]);
    assert_eq!(page_keys(&s), base);
    let first: Vec<&ItemId> = s.layout().pages()[0]
        .tiles()
        .iter()
        .map(|t| match t {
            tidy_core::Tile::Icon(i) => i.id(),
            other => panic!("expected an icon, got {other:?}"),
        })
        .collect();
    assert_eq!(first, [&id("a"), &id("b"), &id("c"), &id("d")]);
}

fn folder(name: &str, members: &[&str]) -> String {
    let apps: String = members.iter().map(|m| app(m)).collect();
    format!(
        "<dict><key>listType</key><string>folder</string><key>displayName</key><string>{name}</string>\
         <key>iconLists</key><array><array>{apps}</array></array></dict>"
    )
}

#[test]
fn a_reread_after_draft_edits_matches_folders_against_the_phone_not_the_draft() {
    let body = format!(
        "<array><array/><array>{}{}</array></array>",
        folder("X", &["a", "b", "c"]),
        folder("Y", &["d", "e", "f"])
    );
    let grid = || Arc::new(Grid::default());
    let mut s = Session::read(&xml_reply(&body), grid(), &tidy_core::Looks::new())
        .unwrap()
        .0;
    let base = folder_keys(&s);
    let [x, y] = [base[0], base[1]];
    // In the draft, X takes Y's name and members, and Y takes X's.
    for (a, b) in [("a", "d"), ("b", "e"), ("c", "f")] {
        s.move_item(&id(a), to(Container::Folder { key: y, page: 0 }))
            .unwrap();
        s.move_item(&id(b), to(Container::Folder { key: x, page: 0 }))
            .unwrap();
    }
    s.rename_folder(x, "Y").unwrap();
    s.rename_folder(y, "X").unwrap();
    s.reread(&xml_reply(&body), grid()).unwrap();
    assert_eq!(folder_keys(&s), base);
}
