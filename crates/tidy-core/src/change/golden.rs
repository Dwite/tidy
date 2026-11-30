//! Golden change lists on synthetic layouts: what `diff` finds, how `describe` writes it, and
//! what `replay` keeps when the phone changed too.
//!
//! Ids are `com.example.appN` (see `testkit`). Nothing here comes from a phone.

#![allow(clippy::many_single_char_names)] // layouts a, b, c, d: the `diff` arguments

use std::sync::Arc;

use super::*;
use crate::EditError;
use crate::WidgetSize;
use crate::id::{DisplayId, KeyAlloc};
use crate::item::{DockTile, Tile};
use crate::layout::Layout;
use crate::testkit::{app, apps_page, dock, folder, icon, id, layout, page, wid};

fn at(container: Container, index: usize) -> Place {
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

/// Merging the edits `a` to `b` into an unchanged phone gives `b`, and merging no edits into a
/// phone that went to `b` gives `b`.
fn assert_exact(a: &Layout, b: &Layout) {
    let r = replay(a, b, a).unwrap();
    assert_eq!(
        r.conflicts,
        vec![],
        "{}",
        diff(a, b).describe(&Names::for_layouts(a, b))
    );
    assert_eq!(r.layout, *b);
    let theirs = replay(a, a, b).unwrap();
    assert_eq!(theirs.conflicts, vec![]);
    assert_eq!(theirs.layout, *b);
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
    assert_exact(&a, &b);
    assert_exact(&a, &c);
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
    assert_exact(&a, &b);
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
    assert_exact(&a, &b);
    assert_exact(&a, &c);
}

#[test]
fn leaving_and_returning_to_the_library() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let (b, _) = a.to_library(&id(13)).unwrap();
    assert_eq!(
        text(&a, &b),
        r#"1. Move "com.example.app13" from page 1, slot 4 to the App Library"#
    );
    assert_exact(&a, &b);
    assert_exact(&b, &a);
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
    assert_exact(&a, &b);

    let Tile::Folder(f) = &b.pages()[0].tiles()[0] else {
        panic!("the folder is first")
    };
    let key = f.key();
    let c = b.rename_folder(key, "Play").unwrap();
    assert_eq!(text(&b, &c), r#"1. Rename folder "Games" to "Play""#);
    assert_exact(&b, &c);

    let d = c.dissolve_folder(key).unwrap();
    assert_eq!(
        text(&c, &d),
        "1. Dissolve folder \"Play\" at page 1, slot 1\n\
         2. Move \"com.example.app10\" from folder \"Play\", page 1, slot 1 to page 1, slot 1\n\
         3. Move \"com.example.app11\" from folder \"Play\", page 1, slot 2 to page 1, slot 2"
    );
    assert_exact(&c, &d);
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
    assert_exact(&a, &b);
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
    assert_exact(&a, &b);

    let un = b.unpin(&id(11)).unwrap();
    assert_eq!(
        text(&b, &un),
        r#"1. Unpin "com.example.app11" from row 2, column 2 of page 1"#
    );
    assert_exact(&b, &un);

    // A move clears the pin of the item. No `Unpinned` is needed for it.
    let moved = mv(&b, 11, at(c, 0));
    assert_eq!(
        text(&b, &moved),
        r#"1. Reorder "com.example.app11" on page 1: slot 2 to slot 1"#
    );
    assert_exact(&b, &moved);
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
    assert_exact(&a, &b);
    // The last icon of a page leaves: the page goes, and its key is not in `after`.
    let c = b.move_to_new_page(&id(31), 0, &mut k).unwrap();
    assert_exact(&b, &c);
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
    assert_exact(&a, &b);
    assert_exact(&b, &a);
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
    let cs = ChangeSet {
        changes: vec![Change::ToLibrary {
            item: evil,
            from: at(Container::Page(page_key(&a, 0)), 0),
        }],
    };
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
    let cs = ChangeSet {
        changes: vec![Change::ToLibrary {
            item: id(10),
            from: at(Container::Dock, 0),
        }],
    };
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

#[test]
fn diff_of_a_folder_with_the_most_pages_tidy_edits_is_empty() {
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
    // An icon into the last folder page: one change, and the merge keeps it.
    let last = crate::MAX_PLACES - 1;
    let b = mv(&a, 1, at(Container::Folder { key, page: last }, 1));
    let cs = diff(&a, &copy(&b));
    assert_eq!(cs.len(), 1, "{cs:?}");
    assert_exact(&a, &b);
    let Some(Tile::Folder(f)) = b.dock().first().cloned().map(DockTile::into_tile) else {
        panic!("the folder is in the dock");
    };
    assert_eq!((f.key(), f.pages().len()), (key, crate::MAX_PLACES));
}

// ---- replay when the phone changed too -----------------------------------------------------

#[test]
fn a_move_is_kept_when_the_phone_changed_another_part() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let p3 = Container::Page(page_key(&a, 2));
    let draft = mv(&a, 12, at(Container::Dock, 3));
    // The phone gained an icon on page 3.
    let phone = a.from_library(app(99), at(p3, 0)).unwrap();
    let r = replay(&a, &draft, &phone).unwrap();
    assert_eq!(r.conflicts, vec![]);
    assert_eq!(r.layout.dock(), draft.dock());
    assert_eq!(r.layout.pages()[0], draft.pages()[0]);
    assert_eq!(r.layout.pages()[2], phone.pages()[2]);
}

#[test]
fn a_part_both_sides_changed_is_a_conflict_and_the_phone_keeps_it() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let (p1, p2) = (page_key(&a, 0), page_key(&a, 1));
    let draft = mv(
        &mv(&a, 12, at(Container::Page(p1), 0)),
        21,
        at(Container::Page(p2), 0),
    );
    let phone = a.from_library(app(99), at(Container::Page(p1), 6)).unwrap();
    let r = replay(&a, &draft, &phone).unwrap();
    assert_eq!(r.conflicts.len(), 1);
    assert_eq!(
        r.conflicts[0].lost,
        Lost::Change(diff(&a, &draft).changes()[0].clone())
    );
    assert_eq!(
        r.conflicts[0].reason,
        ConflictReason::BothChanged(Part::Page(p1))
    );
    assert_eq!(r.layout.pages()[0], phone.pages()[0]);
    assert_eq!(r.layout.pages()[1], draft.pages()[1]);
    assert_eq!(
        r.conflicts[0].describe(&Names::for_layouts(&a, &draft)),
        "Not applied: Reorder \"com.example.app12\" on page 1: slot 3 to slot 1: the phone \
         changed page 1 too"
    );
}

#[test]
fn a_move_out_of_a_part_the_phone_changed_keeps_no_edit() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let p1 = Container::Page(page_key(&a, 0));
    // Two edits; the move to the dock needs page 1, which the phone changed.
    let draft = mv(
        &mv(&a, 12, at(Container::Dock, 3)),
        31,
        at(Container::Page(page_key(&a, 1)), 0),
    );
    let phone = a.from_library(app(99), at(p1, 0)).unwrap();
    let r = replay(&a, &draft, &phone).unwrap();
    assert_eq!(r.layout, phone);
    assert_eq!(r.conflicts.len(), diff(&a, &draft).len());
    assert!(
        r.conflicts
            .iter()
            .any(|c| c.reason == ConflictReason::Unmergeable),
        "{:?}",
        r.conflicts
    );
}

#[test]
fn another_grid_keeps_no_edit() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let draft = mv(&a, 12, at(Container::Dock, 3));
    let grid = Arc::new(crate::Grid {
        rows: 5,
        ..crate::Grid::default()
    });
    let phone = Layout::new(grid, Arc::new(a.dock().to_vec()), a.pages().to_vec()).unwrap();
    let r = replay(&a, &draft, &phone).unwrap();
    assert_eq!(r.layout, phone);
    assert!(
        r.conflicts
            .iter()
            .all(|c| c.reason == ConflictReason::GridChanged)
    );
}

#[test]
fn a_rename_of_a_folder_the_phone_changed_is_a_conflict() {
    let mut k = KeyAlloc::new();
    let f = folder(&mut k, &[&[40, 41], &[42]]);
    let key = f.key();
    let a = layout(
        dock(&[1]),
        vec![page(&mut k, vec![Tile::Folder(f), icon(2)])],
    );
    let draft = a.rename_folder(key, "Mine").unwrap();
    let phone = a
        .move_item(&id(42), at(Container::Page(page_key(&a, 0)), 2))
        .unwrap();
    let r = replay(&a, &draft, &phone).unwrap();
    assert_eq!(r.layout, phone);
    assert_eq!(r.conflicts.len(), 1);
    assert_eq!(
        r.conflicts[0].reason,
        ConflictReason::BothChanged(Part::Folder(key))
    );
}

#[test]
fn a_view_only_read_refuses_the_merge() {
    let mut k = KeyAlloc::new();
    let a = base(&mut k);
    let draft = mv(&a, 12, at(Container::Dock, 3));
    let p = page(&mut k, vec![]);
    let view_only = Layout::from_decoded(
        a.grid().clone(),
        Arc::new(a.dock().to_vec()),
        vec![p],
        Some(crate::ReadOnly::TooLarge),
        None,
        None,
        crate::layout::TopForm::List,
    );
    assert!(matches!(
        replay(&a, &draft, &view_only),
        Err(EditError::ReadOnly(_))
    ));
}
