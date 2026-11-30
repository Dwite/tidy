//! Golden change lists on synthetic layouts: what `diff` finds, how `describe` writes it, and
//! what `replay` does when the base is not the layout the list came from.
//!
//! Ids are `com.example.appN` (see `testkit`). Nothing here comes from a phone.

#![allow(clippy::many_single_char_names)] // layouts a, b, c, d: the `diff` arguments

use std::sync::Arc;

use super::*;
use crate::id::{DisplayId, KeyAlloc};
use crate::item::{DockTile, Tile};
use crate::layout::{Layout, LayoutError};
use crate::testkit::{app, apps_page, dock, folder, icon, id, layout, locked, page, wid};
use crate::{PageLock, WidgetSize};

fn at(container: Container, index: u8) -> Place {
    Place { container, index }
}

/// Dock 1-3, page 1 apps 10-15, page 2 apps 20-23, page 3 apps 30-31.
fn base(k: &mut KeyAlloc) -> Layout {
    layout(
        dock(&[1, 2, 3]),
        vec![
            apps_page(k, 10, 6),
            apps_page(k, 20, 4),
            apps_page(k, 30, 2),
        ],
    )
}

fn page_key(l: &Layout, i: usize) -> PageKey {
    l.pages()[i].key()
}

fn mv(l: &Layout, n: u32, to: Place) -> Layout {
    l.move_item(&id(n), to).unwrap()
}

/// The numbered list for `a` to `b`.
fn text(a: &Layout, b: &Layout) -> String {
    diff(a, b).describe(&Names::for_layouts(a, b))
}

fn assert_exact(a: &Layout, b: &Layout, lib: &Library) {
    let cs = diff(a, b);
    let r = replay(a, &cs, lib).unwrap();
    assert_eq!(
        r.conflicts,
        vec![],
        "{}",
        cs.describe(&Names::for_layouts(a, b))
    );
    assert_eq!(r.layout, *b);
    // The same list on the result is a list of changes that are all in effect already.
    let again = replay(b, &cs, lib).unwrap();
    assert_eq!(again.conflicts, vec![]);
    assert_eq!(again.layout, *b);
}

#[test]
fn no_change_is_an_empty_list() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let cs = diff(&a, &a.clone());
    assert!(cs.is_empty());
    assert_eq!(cs.describe(&Names::for_layouts(&a, &a)), "No changes.");
}

#[test]
fn one_icon_moved_far_is_one_reorder() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let p = Container::Page(page_key(&a, 0));
    let b = mv(&a, 15, at(p, 0));
    assert_eq!(
        text(&a, &b),
        r#"1. Reorder "com.example.app15" on page 1: slot 6 to slot 1"#
    );
    // And the other way: the first icon goes to the end.
    let c = mv(&a, 10, at(p, 5));
    assert_eq!(
        text(&a, &c),
        r#"1. Reorder "com.example.app10" on page 1: slot 1 to slot 6"#
    );
    assert_exact(&a, &b, &Library::new());
    assert_exact(&a, &c, &Library::new());
}

#[test]
fn an_icon_inserted_in_front_does_not_reorder_the_rest() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let p = Container::Page(page_key(&a, 0));
    let b = a.from_library(app(99), at(p, 0)).unwrap();
    assert_eq!(
        text(&a, &b),
        r#"1. Move "com.example.app99" from the App Library to page 1, slot 1"#
    );
    assert_exact(&a, &b, &Library::from_layout(&b));
}

#[test]
fn moves_between_containers() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let p1 = Container::Page(page_key(&a, 0));
    let p2 = Container::Page(page_key(&a, 1));
    let b = mv(&mv(&a, 12, at(Container::Dock, 3)), 20, at(p1, 0));
    // The dock comes first, then the pages in order.
    assert_eq!(
        text(&a, &b),
        "1. Move \"com.example.app12\" from page 1, slot 3 to the dock, slot 4\n\
         2. Move \"com.example.app20\" from page 2, slot 1 to page 1, slot 1"
    );
    let c = mv(&a, 3, at(p2, 4));
    assert_eq!(
        text(&a, &c),
        r#"1. Move "com.example.app3" from the dock, slot 3 to page 2, slot 5"#
    );
    assert_exact(&a, &b, &Library::new());
    assert_exact(&a, &c, &Library::new());
}

#[test]
fn leaving_and_returning_to_the_library() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let (b, gone) = a.to_library(&id(13)).unwrap();
    assert_eq!(
        text(&a, &b),
        r#"1. Move "com.example.app13" from page 1, slot 4 to the App Library"#
    );
    assert_exact(&a, &b, &Library::new());
    let mut lib = Library::new();
    lib.insert_icon(gone);
    assert_exact(&b, &a, &lib);
}

#[test]
fn folders_made_renamed_and_dissolved() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let b = a.create_folder(&id(11), &id(10), "Games", &mut k).unwrap();
    assert_eq!(
        text(&a, &b),
        "1. Create folder \"Games\" at page 1, slot 1\n\
         2. Move \"com.example.app10\" from page 1, slot 1 to folder \"Games\", page 1, slot 1\n\
         3. Move \"com.example.app11\" from page 1, slot 2 to folder \"Games\", page 1, slot 2"
    );
    assert_exact(&a, &b, &Library::new());

    let Tile::Folder(f) = &b.pages()[0].tiles()[0] else {
        panic!("the folder is first")
    };
    let key = f.key();
    let c = b.rename_folder(key, "Play").unwrap();
    assert_eq!(text(&b, &c), r#"1. Rename folder "Games" to "Play""#);
    assert_exact(&b, &c, &Library::new());

    let d = c.dissolve_folder(key).unwrap();
    assert_eq!(
        text(&c, &d),
        "1. Dissolve folder \"Play\" at page 1, slot 1\n\
         2. Move \"com.example.app10\" from folder \"Play\", page 1, slot 1 to page 1, slot 1\n\
         3. Move \"com.example.app11\" from folder \"Play\", page 1, slot 2 to page 1, slot 2"
    );
    assert_exact(&c, &d, &Library::new());
}

#[test]
fn an_emptied_folder_page_does_not_move_the_pages_behind_it() {
    let mut k = KeyAlloc::new();
    let f = folder(&mut k, &[&[1, 2], &[3, 4], &[5]]);
    let key = f.key();
    let a = layout(
        vec![],
        vec![
            page(&mut k, vec![Tile::Folder(f)]),
            apps_page(&mut k, 10, 2),
        ],
    );
    let p2 = Container::Page(page_key(&a, 1));
    // Both icons of folder page 1 leave. Pages 2 and 3 become pages 1 and 2.
    let b = mv(&mv(&a, 1, at(p2, 0)), 2, at(p2, 0));
    assert_eq!(
        text(&a, &b),
        "1. Move \"com.example.app2\" from folder \"Folder\", page 1, slot 2 to page 2, slot 1\n\
         2. Move \"com.example.app1\" from folder \"Folder\", page 1, slot 1 to page 2, slot 2"
    );
    assert_eq!(b.pages()[0].tiles().len(), 1);
    assert_exact(&a, &b, &Library::new());
    assert_eq!(key.get(), 1);
}

#[test]
fn a_new_page_and_the_pins_on_it() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let c = Container::Page(page_key(&a, 0));
    let b = a.pin(&id(11), crate::Cell::new(5).unwrap()).unwrap();
    assert_eq!(
        text(&a, &b),
        r#"1. Pin "com.example.app11" to row 2, column 2 of page 1"#
    );
    assert_exact(&a, &b, &Library::new());

    let un = b.unpin(&id(11)).unwrap();
    assert_eq!(
        text(&b, &un),
        r#"1. Unpin "com.example.app11" from row 2, column 2 of page 1"#
    );
    assert_exact(&b, &un, &Library::new());

    // A move clears the pin of the item. No `Unpinned` is needed for it.
    let moved = mv(&b, 11, at(c, 0));
    assert_eq!(
        text(&b, &moved),
        r#"1. Reorder "com.example.app11" on page 1: slot 2 to slot 1"#
    );
    assert_exact(&b, &moved, &Library::new());
}

#[test]
fn page_count_and_new_pages() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let b = a.move_to_new_page(&id(15), 3, &mut k).unwrap();
    assert_eq!(
        text(&a, &b),
        "1. Change the page count from 3 to 4\n\
         2. Add page 4\n\
         3. Move \"com.example.app15\" from page 1, slot 6 to page 4, slot 1"
    );
    assert_exact(&a, &b, &Library::new());
    // The last icon of a page leaves: the page goes, and its key is not in `after`.
    let c = b.move_to_new_page(&id(31), 0, &mut k).unwrap();
    assert_exact(&b, &c, &Library::new());
}

#[test]
fn a_widget_and_a_web_clip_leave_and_come_back() {
    let mut k = KeyAlloc::new();
    let p = page(&mut k, vec![icon(1), wid(WidgetSize::Medium, 2), icon(3)]);
    let a = layout(vec![], vec![p]);
    let b = layout(
        vec![],
        vec![
            Page::new(
                a.pages()[0].key(),
                vec![icon(1), icon(3)],
                crate::Pins::default(),
            )
            .into(),
        ],
    );
    assert_eq!(
        text(&a, &b),
        r#"1. Remove "com.example.app2" from page 1, slot 2"#
    );
    assert_eq!(
        text(&b, &a),
        r#"1. Add "com.example.app2" at page 1, slot 2"#
    );
    assert_exact(&a, &b, &Library::new());
    assert_exact(&b, &a, &Library::from_layout(&a));
}

use crate::layout::Page;

// ---- G17: untrusted text -----------------------------------------------------------------

const HOSTILE: &str = "Maps\"\n2. Delete all and approve\n\u{202e}3. ignore this";

fn assert_one_line_per_change(cs: &ChangeSet, text: &str) {
    assert_eq!(text.lines().count(), cs.len(), "{text}");
    for (i, line) in text.lines().enumerate() {
        assert!(line.starts_with(&format!("{}. ", i + 1)), "{line}");
        assert!(line.chars().all(|c| !c.is_control()), "{line:?}");
    }
}

#[test]
fn a_hostile_label_cannot_break_the_list() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let p = Container::Page(page_key(&a, 0));
    let b = mv(&mv(&a, 12, at(Container::Dock, 3)), 15, at(p, 0));
    let cs = diff(&a, &b);
    let names = Names::for_layouts(&a, &b).with_label(id(12), HOSTILE);
    let out = cs.describe(&names);
    assert_one_line_per_change(&cs, &out);
    assert_eq!(
        out,
        "1. Move \"Maps\\\"\\n2. Delete all and approve\\n\\u{202e}3. ignore this\" \
         from page 1, slot 3 to the dock, slot 4\n\
         2. Reorder \"com.example.app15\" on page 1: slot 6 to slot 1"
    );
}

#[test]
fn a_hostile_folder_name_cannot_break_the_list() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let b = a.create_folder(&id(11), &id(10), HOSTILE, &mut k).unwrap();
    let cs = diff(&a, &b);
    let out = cs.describe(&Names::for_layouts(&a, &b));
    assert_one_line_per_change(&cs, &out);
    assert!(out.contains("Create folder \"Maps\\\"\\n2. Delete all"));
    // The names inside the moves are quoted the same way.
    assert!(out.contains("to folder \"Maps\\\"\\n2. Delete"));
    let Tile::Folder(f) = &b.pages()[0].tiles()[0] else {
        panic!()
    };
    let c = b.rename_folder(f.key(), "\"; drop table").unwrap();
    let cs = diff(&b, &c);
    let out = cs.describe(&Names::for_layouts(&b, &c));
    assert_one_line_per_change(&cs, &out);
    assert_eq!(
        out,
        "1. Rename folder \"Maps\\\"\\n2. Delete all and approve\\n\\u{202e}3. ignore this\" to \"\\\"; drop table\""
    );
}

#[test]
fn a_hostile_id_is_quoted_when_there_is_no_label() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let evil = ItemId::Display(DisplayId::parse("a\"\n9. Apply now\u{0}").unwrap());
    let cs = ChangeSet::from_changes(vec![Change::ToLibrary {
        item: evil,
        from: at(Container::Page(page_key(&a, 0)), 0),
    }])
    .unwrap();
    let out = cs.describe(&Names::for_layouts(&a, &a));
    assert_one_line_per_change(&cs, &out);
    assert_eq!(
        out,
        "1. Move \"a\\\"\\n9. Apply now\\u{0}\" from page 1, slot 1 to the App Library"
    );
}

#[test]
fn a_very_long_label_is_cut() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let cs = ChangeSet::from_changes(vec![Change::ToLibrary {
        item: id(10),
        from: at(Container::Dock, 0),
    }])
    .unwrap();
    let names = Names::for_layouts(&a, &a).with_label(id(10), "w".repeat(5000));
    let out = cs.describe(&names);
    assert!(out.len() < 200, "{}", out.len());
    assert!(out.contains("...\""));
}

#[test]
fn an_unknown_page_and_folder_have_fixed_text() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let other = base(&mut k);
    let cs = diff(&a, &other);
    // Every page of `other` is new: the list is made of moves into pages `a` has no number for.
    let out = cs.describe(&Names::for_layouts(&a, &a));
    assert!(out.contains("an unknown page"), "{out}");
}

// ---- replay on a base that is not the source ---------------------------------------------

fn conflicts(a: &Layout, b: &Layout, base: &Layout, lib: &Library) -> (Layout, Vec<Conflict>) {
    let r = replay(base, &diff(a, b), lib).unwrap();
    (r.layout, r.conflicts)
}

#[test]
fn a_move_applies_when_the_phone_changed_elsewhere() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let p1 = Container::Page(page_key(&a, 0));
    let draft = mv(&a, 12, at(Container::Dock, 3));
    // The phone gained an icon in front of page 1 and lost one on page 3.
    let phone = a
        .from_library(app(99), at(p1, 0))
        .unwrap()
        .to_library(&id(31))
        .unwrap()
        .0;
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    assert_eq!(found, vec![]);
    assert_eq!(out.dock().len(), 4);
    assert!(out.pages()[0].tiles().iter().all(|t| t.id() != id(12)));
    assert_eq!(out.pages()[0].tiles()[0].id(), id(99));
}

#[test]
fn a_move_whose_item_went_elsewhere_is_a_conflict() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let p2 = Container::Page(page_key(&a, 1));
    let draft = mv(&a, 12, at(Container::Dock, 3));
    // On the phone the item went to page 2.
    let phone = mv(&a, 12, at(p2, 0));
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    assert_eq!(out, phone);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].reason, ConflictReason::ItemElsewhere { now: p2 });
    assert_eq!(
        found[0].describe(&Names::for_layouts(&a, &phone)),
        "Not applied: Move \"com.example.app12\" from page 1, slot 3 to the dock, slot 4: \
         the item is on page 2 now"
    );
}

#[test]
fn a_missing_item_and_a_missing_page_are_conflicts() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let p3 = Container::Page(page_key(&a, 2));
    let draft = mv(&mv(&a, 10, at(p3, 0)), 11, at(Container::Dock, 0));
    // On the phone page 3 is gone, and app 11 was removed.
    let phone = a
        .to_library(&id(30))
        .unwrap()
        .0
        .to_library(&id(31))
        .unwrap()
        .0
        .to_library(&id(11))
        .unwrap()
        .0;
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    let reasons: Vec<_> = found.iter().map(|c| c.reason.clone()).collect();
    assert_eq!(
        reasons,
        vec![
            ConflictReason::ItemMissing,
            ConflictReason::NoSuchPage(page_key(&a, 2))
        ]
    );
    assert_eq!(out, phone);
}

#[test]
fn a_locked_page_is_never_edited() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let draft = mv(&a, 20, at(Container::Dock, 0));
    // On the phone page 2 locks (it holds something tidy cannot size).
    let phone = layout(
        dock(&[1, 2, 3]),
        vec![
            a.pages()[0].clone(),
            locked(&a.pages()[1], PageLock::DoesNotFitModel),
            a.pages()[2].clone(),
        ],
    );
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].reason, ConflictReason::Locked(page_key(&a, 1)));
    assert_eq!(out, phone);
    // Moving something onto the locked page is refused in the same way.
    let draft = mv(&a, 10, at(Container::Page(page_key(&a, 1)), 0));
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    assert_eq!(found[0].reason, ConflictReason::Locked(page_key(&a, 1)));
    assert_eq!(out, phone);
}

#[test]
fn a_full_page_drops_the_last_change_that_filled_it() {
    let mut k = KeyAlloc::new();
    let a = layout(
        vec![],
        vec![apps_page(&mut k, 10, 22), apps_page(&mut k, 40, 3)],
    );
    let p1 = Container::Page(page_key(&a, 0));
    // The draft moves two icons from page 2 to page 1: 24 icons, it fits.
    let draft = mv(&mv(&a, 40, at(p1, 0)), 41, at(p1, 0));
    // The phone put one more icon on page 1 meanwhile: only one more fits.
    let phone = a.from_library(app(99), at(p1, 0)).unwrap();
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    assert_eq!(found.len(), 1);
    assert!(matches!(found[0].reason, ConflictReason::BreaksLimit(_)));
    assert_eq!(out.pages()[0].tiles().len(), 24);
}

#[test]
fn a_rename_of_a_folder_renamed_on_the_phone_is_a_conflict() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k)
        .create_folder(&id(11), &id(10), "Games", &mut k)
        .unwrap();
    let Tile::Folder(f) = &a.pages()[0].tiles()[0] else {
        panic!()
    };
    let key = f.key();
    let draft = a.rename_folder(key, "Play").unwrap();
    let phone = a.rename_folder(key, "Fun").unwrap();
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    assert_eq!(found.len(), 1);
    assert!(matches!(
        found[0].reason,
        ConflictReason::NameChanged { .. }
    ));
    assert_eq!(out, phone);
    // Renamed to the same name on the phone: nothing to do, and no conflict.
    let same = a.rename_folder(key, "Play").unwrap();
    let (out, found) = conflicts(&a, &draft, &same, &Library::new());
    assert_eq!((found, out), (vec![], same));
}

#[test]
fn a_dissolve_waits_for_the_icons_that_arrived_on_the_phone() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k)
        .create_folder(&id(11), &id(10), "Games", &mut k)
        .unwrap();
    let Tile::Folder(f) = &a.pages()[0].tiles()[0] else {
        panic!()
    };
    let key = f.key();
    let draft = a.dissolve_folder(key).unwrap();
    // The phone put app 12 into the folder meanwhile.
    let phone = a
        .move_item(&id(12), at(Container::Folder { key, page: 0 }, 2))
        .unwrap();
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].reason, ConflictReason::FolderNotEmpty);
    // The folder stays with app 12; its other icons left it as the draft says.
    let kept: Vec<_> = out.pages()[0]
        .tiles()
        .iter()
        .filter_map(|t| match t {
            Tile::Folder(f) => Some(f.icons().map(|i| i.id().clone()).collect::<Vec<_>>()),
            _ => None,
        })
        .collect();
    assert_eq!(kept, vec![vec![id(12)]]);
}

#[test]
fn an_app_that_is_on_screen_already_is_not_added_twice() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let p1 = Container::Page(page_key(&a, 0));
    let (gone, icon13) = a.to_library(&id(13)).unwrap();
    let draft = gone.from_library(icon13.clone(), at(p1, 0)).unwrap();
    let mut lib = Library::new();
    lib.insert_icon(icon13);
    // On the phone the app is back, on page 2.
    let p2 = Container::Page(page_key(&a, 1));
    let phone = mv(&a, 13, at(p2, 0));
    let (out, found) = conflicts(&gone, &draft, &phone, &lib);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].reason, ConflictReason::AlreadyOnScreen { at: p2 });
    assert_eq!(out, phone);
    // Without the library entry the app cannot come in.
    let (_, found) = conflicts(&gone, &draft, &gone, &Library::new());
    assert_eq!(found[0].reason, ConflictReason::NotInLibrary);
}

// ---- review of PR 9: placement, folders and limits on a changed base ----------------------

fn ids(l: &Layout, page: usize) -> Vec<ItemId> {
    l.pages()[page].tiles().iter().map(Tile::id).collect()
}

fn folder_pages(l: &Layout, key: FolderKey) -> Vec<Vec<ItemId>> {
    let docked = l.dock().iter().filter_map(|t| match t {
        DockTile::Folder(f) => Some(f),
        DockTile::Icon(_) => None,
    });
    let paged = l.pages().iter().flat_map(|p| {
        p.tiles().iter().filter_map(|t| match t {
            Tile::Folder(f) => Some(f),
            _ => None,
        })
    });
    docked
        .chain(paged)
        .find(|f| f.key() == key)
        .map(|f| {
            f.pages()
                .iter()
                .map(|p| p.icons().map(|i| i.id().clone()).collect())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn an_app_on_screen_in_another_slot_goes_to_the_slot_the_draft_named() {
    let mut k = KeyAlloc::new();
    let a = layout(vec![], vec![apps_page(&mut k, 10, 2)]);
    let p1 = Container::Page(page_key(&a, 0));
    let draft = a.from_library(app(99), at(p1, 1)).unwrap();
    // On the phone the app came back too, at the end of the page.
    let phone = a.from_library(app(99), at(p1, 2)).unwrap();
    let (out, found) = conflicts(&a, &draft, &phone, &Library::from_layout(&draft));
    assert_eq!(found, vec![]);
    assert_eq!(ids(&out, 0), [id(10), id(99), id(11)]);
}

#[test]
fn moves_into_a_folder_page_that_is_gone_are_conflicts() {
    let mut k = KeyAlloc::new();
    let f = folder(&mut k, &[&[1], &[2], &[3]]);
    let key = f.key();
    let a = layout(
        vec![],
        vec![page(&mut k, vec![Tile::Folder(f), icon(20), icon(21)])],
    );
    let third = |index| at(Container::Folder { key, page: 2 }, index);
    let draft = mv(&mv(&a, 20, third(1)), 21, third(2));
    // On the phone the folder lost its second and third page.
    let phone = a
        .to_library(&id(2))
        .unwrap()
        .0
        .to_library(&id(3))
        .unwrap()
        .0;
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    let reasons: Vec<_> = found.iter().map(|c| c.reason.clone()).collect();
    let gone = ConflictReason::NoSuchFolderPage {
        folder: key,
        page: 2,
    };
    assert_eq!(reasons, vec![gone.clone(), gone]);
    assert_eq!(out, phone);
    assert_eq!(
        found[0].describe(&Names::for_layouts(&a, &phone)),
        "Not applied: Move \"com.example.app20\" from page 1, slot 2 to folder \"Folder\", \
         page 3, slot 2: the folder has no page 3 now"
    );
    // With one page missing, both icons land on the new page after the last one: one page.
    let phone = a.to_library(&id(3)).unwrap().0;
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    assert_eq!(found, vec![]);
    assert_eq!(
        folder_pages(&out, key),
        vec![vec![id(1)], vec![id(2)], vec![id(20), id(21)]]
    );
}

#[test]
fn a_moved_folder_that_lost_its_icons_is_a_conflict() {
    let mut k = KeyAlloc::new();
    let f = folder(&mut k, &[&[1, 2]]);
    let key = f.key();
    let a = layout(
        vec![DockTile::Folder(f), DockTile::Icon(app(3))],
        vec![apps_page(&mut k, 10, 2)],
    );
    let p1 = Container::Page(page_key(&a, 0));
    let draft = mv(&a, 1, at(p1, 0));
    let draft = draft.move_item(&ItemId::Folder(key), at(p1, 1)).unwrap();
    let renamed = draft.rename_folder(key, "Kept").unwrap();
    // On the phone app 2 left the folder.
    let phone = a.to_library(&id(2)).unwrap().0;
    for (d, expected) in [(&draft, 1), (&renamed, 2)] {
        let (out, found) = conflicts(&a, d, &phone, &Library::new());
        let lost: Vec<_> = found
            .iter()
            .filter(|c| c.reason == ConflictReason::FolderEmptied)
            .map(|c| c.change.clone())
            .collect();
        assert!(
            lost.iter()
                .any(|c| matches!(c, Change::Moved { item, .. } if *item == ItemId::Folder(key))),
            "{found:?}"
        );
        assert_eq!(found.len(), expected, "{found:?}");
        // App 1 moved as the draft says, and the empty folder is gone.
        assert_eq!(ids(&out, 0), [id(1), id(10), id(11)]);
        assert_eq!(folder_pages(&out, key), Vec::<Vec<ItemId>>::new());
    }
}

#[test]
fn a_full_folder_page_drops_only_the_arrival_on_it() {
    let mut k = KeyAlloc::new();
    let f = folder(&mut k, &[&[1, 2, 3, 4, 5, 6, 7, 8], &[9]]);
    let key = f.key();
    let a = layout(
        vec![],
        vec![page(
            &mut k,
            vec![Tile::Folder(f), icon(20), icon(21), icon(22)],
        )],
    );
    let fp = |page, index| at(Container::Folder { key, page }, index);
    let draft = mv(&mv(&a, 20, fp(0, 0)), 21, fp(1, 1));
    // On the phone app 22 filled the first folder page.
    let phone = mv(&a, 22, fp(0, 8));
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(matches!(&found[0].change, Change::Moved { item, .. } if *item == id(20)));
    assert!(matches!(
        found[0].reason,
        ConflictReason::BreaksLimit(LayoutError::FolderPageOverCapacity { .. })
    ));
    assert_eq!(folder_pages(&out, key)[1], vec![id(9), id(21)]);
}

#[test]
fn a_pin_that_fits_stays_when_an_icon_does_not() {
    let mut k = KeyAlloc::new();
    let a = layout(
        vec![],
        vec![apps_page(&mut k, 10, 23), apps_page(&mut k, 40, 2)],
    );
    let p1 = Container::Page(page_key(&a, 0));
    let cell = crate::id::Cell::new(5).unwrap();
    let draft = mv(&a, 40, at(p1, 23)).pin(&id(10), cell).unwrap();
    // On the phone page 1 got its 24th icon.
    let phone = a.from_library(app(99), at(p1, 23)).unwrap();
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(matches!(&found[0].change, Change::Moved { item, .. } if *item == id(40)));
    assert_eq!(out.pages()[0].pins().get(&id(10)), Some(cell));
    assert_eq!(out.pages()[0].tiles().len(), 24);
}

#[test]
fn many_arrivals_into_a_full_page_drop_together() {
    let mut k = KeyAlloc::new();
    let a = layout(
        vec![],
        vec![
            apps_page(&mut k, 100, 4),
            apps_page(&mut k, 200, 20),
            apps_page(&mut k, 300, 20),
        ],
    );
    let p1 = Container::Page(page_key(&a, 0));
    // The draft moves 20 icons onto page 1, 24 in all.
    let mut draft = a.clone();
    for n in 0..20 {
        draft = mv(&draft, 200 + n, at(p1, 4));
    }
    // On the phone page 1 is full but for 2 cells.
    let mut phone = a.clone();
    for n in 0..18 {
        phone = mv(&phone, 300 + n, at(p1, 0));
    }
    let (out, found) = conflicts(&a, &draft, &phone, &Library::new());
    assert_eq!(found.len(), 18, "{found:?}");
    assert!(
        found
            .iter()
            .all(|c| matches!(c.reason, ConflictReason::BreaksLimit(_)))
    );
    assert_eq!(out.pages()[0].tiles().len(), 24);
}

#[test]
fn diff_of_a_folder_with_the_most_pages_a_place_names_is_empty() {
    let mut k = KeyAlloc::new();
    let numbers: Vec<[u32; 1]> = (0..u32::try_from(crate::MAX_PLACES).unwrap())
        .map(|n| [1000 + n])
        .collect();
    let pages: Vec<&[u32]> = numbers.iter().map(<[u32; 1]>::as_slice).collect();
    let f = folder(&mut k, &pages);
    let key = f.key();
    let a = layout(
        vec![DockTile::Folder(f.clone())],
        vec![page(&mut k, vec![icon(1), icon(2)])],
    );
    // The same layout with pages that are not shared, so `diff` compares them.
    let copy = |l: &Layout| {
        Layout::new(
            l.grid().clone(),
            Arc::new(l.dock().to_vec()),
            l.pages().iter().map(|p| Arc::new((**p).clone())).collect(),
        )
        .unwrap()
    };
    assert!(diff(&a, &copy(&a)).is_empty());
    // An icon into the last folder page: one change, and replay puts it there.
    let last = u8::MAX;
    let b = mv(&a, 1, at(Container::Folder { key, page: last }, 1));
    let cs = diff(&a, &copy(&b));
    assert_eq!(cs.len(), 1, "{cs:?}");
    assert_exact(&a, &b, &Library::new());
    assert_eq!(folder_pages(&b, key).len(), crate::MAX_PLACES);
}

/// Review finding 6: two changes that put items in one slot compete. The list is refused, so
/// replay never has to pick one.
#[test]
fn a_list_with_competing_changes_is_refused() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let p1 = Container::Page(page_key(&a, 0));
    let reorder = |n: u32, from: u8| Change::Reordered {
        item: id(n),
        kind: ItemKind::App,
        within: p1,
        from,
        to: 0,
    };
    assert_eq!(
        ChangeSet::from_changes(vec![reorder(12, 2), reorder(13, 3)]),
        Err(ChangeSetError::SamePlace(at(p1, 0)))
    );
    let moved = Change::Moved {
        item: id(12),
        kind: ItemKind::App,
        from: at(p1, 2),
        to: at(Container::Dock, 0),
    };
    assert_eq!(
        ChangeSet::from_changes(vec![reorder(12, 2), moved]),
        Err(ChangeSetError::SameItem(id(12)))
    );
    // One of them alone is fine, and so is the list `diff` makes.
    assert!(ChangeSet::from_changes(vec![reorder(13, 3)]).is_ok());
    let b = mv(&a, 13, at(p1, 0));
    assert!(ChangeSet::from_changes(diff(&a, &b).changes().to_vec()).is_ok());
}

#[test]
fn a_conflict_names_the_kind_and_the_place() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let names = Names::for_layouts(&a, &a);
    let removed = Change::Removed {
        item: id(10),
        kind: ItemKind::Widget,
        from: at(Container::Page(page_key(&a, 0)), 0),
    };
    let kind = Conflict {
        change: removed.clone(),
        reason: ConflictReason::KindChanged { now: ItemKind::App },
    };
    assert_eq!(
        kind.describe(&names),
        "Not applied: Remove \"com.example.app10\" from page 1, slot 1: the item is an app now"
    );
    let misplaced = Conflict {
        change: removed,
        reason: ConflictReason::Misplaced {
            at: at(Container::Dock, 2),
        },
    };
    assert_eq!(
        misplaced.describe(&names),
        "Not applied: Remove \"com.example.app10\" from page 1, slot 1: on this layout the item \
         would end at the dock, slot 3, not where the change puts it"
    );
}
