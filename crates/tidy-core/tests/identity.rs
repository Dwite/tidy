//! G5: folder and page keys survive a re-read only when the match is unambiguous.

mod common;

use std::sync::Arc;

use tidy_core::{FolderKey, Grid, Layout, PageKey, Session};

use common::*;

fn app(i: &str) -> String {
    format!(
        "<dict><key>bundleIdentifier</key><string>com.example.{i}</string>\
         <key>displayIdentifier</key><string>com.example.{i}</string></dict>"
    )
}

fn folder(name: &str, members: &[&str]) -> String {
    let apps: String = members.iter().map(|m| app(m)).collect();
    format!(
        "<dict><key>listType</key><string>folder</string><key>displayName</key><string>{name}</string>\
         <key>iconLists</key><array><array>{apps}</array></array></dict>"
    )
}

/// A state with the given pages. Each page is a list of item XML snippets.
fn state(pages: &[Vec<String>]) -> String {
    let pages = pages
        .iter()
        .map(|p| format!("<array>{}</array>", p.concat()))
        .collect::<Vec<_>>()
        .concat();
    format!("<array><array/>{pages}</array>")
}

/// Read `body` in `session`: the first read opens it, later reads are re-reads against its
/// current layout.
fn read(body: &str, session: &mut Option<Session>) -> Layout {
    let reply = xml_reply(body);
    let grid = Arc::new(Grid::default());
    match session {
        Some(s) => {
            s.reread(&reply, grid).unwrap();
        }
        None => {
            *session = Some(
                Session::read(&reply, grid, &tidy_core::Looks::new())
                    .unwrap()
                    .0,
            );
        }
    }
    session.as_ref().unwrap().layout().clone()
}

fn page_keys(l: &Layout) -> Vec<PageKey> {
    l.pages().iter().map(|p| p.key()).collect()
}

fn folder_keys(l: &Layout) -> Vec<FolderKey> {
    folders(l).iter().map(|f| f.key()).collect()
}

fn names(n: usize, prefix: &str) -> Vec<String> {
    (0..n).map(|i| format!("{prefix}{i}")).collect()
}

fn apps(ids: &[String]) -> Vec<String> {
    ids.iter().map(|i| app(i)).collect()
}

#[test]
fn first_read_hands_out_keys_in_reading_order() {
    let s = state(&[
        vec![folder("A", &["a1"]), folder("B", &["b1"])],
        vec![app("x")],
    ]);
    let l = read(&s, &mut None);
    assert_eq!(
        page_keys(&l).iter().map(|k| k.get()).collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(
        folder_keys(&l).iter().map(|k| k.get()).collect::<Vec<_>>(),
        [1, 2]
    );
}

#[test]
fn unchanged_reread_keeps_every_key_and_shares_pages() {
    let s = state(&[
        vec![folder("A", &["a1", "a2"]), app("x")],
        vec![app("y"), app("z")],
    ]);
    let mut session = None;
    let first = read(&s, &mut session);
    let second = read(&s, &mut session);
    assert_eq!(first, second);
    assert_eq!(page_keys(&first), page_keys(&second));
    assert_eq!(folder_keys(&first), folder_keys(&second));
    for (a, b) in first.pages().iter().zip(second.pages()) {
        assert!(Arc::ptr_eq(a, b), "unchanged page is shared");
    }
}

#[test]
fn one_icon_moved_between_pages_keeps_both_page_keys() {
    let p1 = names(8, "p");
    let p2 = names(8, "q");
    let before = state(&[apps(&p1), apps(&p2)]);
    let mut moved = p1.clone();
    let m = moved.pop().unwrap();
    let mut p2b = p2.clone();
    p2b.push(m);
    let after = state(&[apps(&moved), apps(&p2b)]);
    let mut session = None;
    let first = read(&before, &mut session);
    let second = read(&after, &mut session);
    assert_eq!(page_keys(&first), page_keys(&second));
    assert!(!Arc::ptr_eq(&first.pages()[0], &second.pages()[0]));
}

#[test]
fn reordered_pages_keep_keys_with_their_content() {
    let (a, b) = (apps(&names(4, "a")), apps(&names(4, "b")));
    let mut session = None;
    let first = read(&state(&[a.clone(), b.clone()]), &mut session);
    let second = read(&state(&[b, a]), &mut session);
    assert_eq!(
        page_keys(&second),
        [first.pages()[1].key(), first.pages()[0].key()]
    );
}

#[test]
fn folder_keeps_key_when_renamed_or_changed_members() {
    let mut session = None;
    let first = read(
        &state(&[vec![folder("Work", &["a", "b", "c", "d"])]]),
        &mut session,
    );
    let renamed = read(
        &state(&[vec![folder("Office", &["a", "b", "c", "d"])]]),
        &mut session,
    );
    assert_eq!(folder_keys(&first), folder_keys(&renamed));
    let grown = read(
        &state(&[vec![folder("Office", &["a", "b", "c", "d", "e"])]]),
        &mut session,
    );
    assert_eq!(folder_keys(&first), folder_keys(&grown));
}

#[test]
fn weak_overlap_gets_a_fresh_key() {
    let mut session = None;
    let first = read(
        &state(&[vec![folder("Work", &["a", "b", "c", "d"])]]),
        &mut session,
    );
    let other = read(
        &state(&[vec![folder("Fun", &["a", "x", "y", "z"])]]),
        &mut session,
    );
    assert_ne!(folder_keys(&first), folder_keys(&other));
}

#[test]
fn same_name_with_no_shared_member_is_not_reused() {
    let mut session = None;
    let first = read(&state(&[vec![folder("Work", &["a", "b"])]]), &mut session);
    let other = read(&state(&[vec![folder("Work", &["x", "y"])]]), &mut session);
    assert_ne!(folder_keys(&first), folder_keys(&other));
}

#[test]
fn split_folder_is_ambiguous_and_neither_half_takes_the_old_key() {
    let mut session = None;
    let first = read(
        &state(&[vec![folder("Work", &["a", "b", "c", "d"])]]),
        &mut session,
    );
    let split = read(
        &state(&[vec![
            folder("Work", &["a", "b", "c"]),
            folder("Work", &["b", "c", "d"]),
        ]]),
        &mut session,
    );
    let old = first.pages()[0].tiles()[0].id();
    for k in folder_keys(&split) {
        assert_ne!(tidy_core::ItemId::Folder(k), old);
    }
    assert_eq!(folder_keys(&split).len(), 2);
    assert_ne!(folder_keys(&split)[0], folder_keys(&split)[1]);
}

#[test]
fn split_page_is_ambiguous_and_gets_fresh_keys() {
    let mut session = None;
    let ids = names(6, "s");
    let first = read(&state(&[apps(&ids)]), &mut session);
    let split = read(&state(&[apps(&ids[..4]), apps(&ids[2..])]), &mut session);
    assert!(
        page_keys(&split)
            .iter()
            .all(|k| !page_keys(&first).contains(k))
    );
}

#[test]
fn keys_of_a_removed_folder_are_not_reissued() {
    let mut session = None;
    let first = read(&state(&[vec![folder("A", &["a1"])]]), &mut session);
    read(&state(&[vec![app("x")]]), &mut session);
    let back = read(&state(&[vec![folder("Z", &["z1"])]]), &mut session);
    assert_ne!(folder_keys(&first), folder_keys(&back));
}

fn empty_folder(name: &str) -> String {
    format!(
        "<dict><key>listType</key><string>folder</string><key>displayName</key><string>{name}</string>\
         <key>iconLists</key><array/></dict>"
    )
}

#[test]
fn a_lone_empty_folder_keeps_its_key_when_the_name_matches() {
    let s = state(&[vec![empty_folder("Empty")]]);
    let mut session = None;
    let first = read(&s, &mut session);
    let second = read(&s, &mut session);
    assert_eq!(folder_keys(&first), folder_keys(&second));
}

#[test]
fn two_identical_empty_folders_are_ambiguous() {
    let s = state(&[vec![empty_folder("Empty"), empty_folder("Empty")]]);
    let mut session = None;
    let first = read(&s, &mut session);
    let second = read(&s, &mut session);
    assert!(
        folder_keys(&second)
            .iter()
            .all(|k| !folder_keys(&first).contains(k))
    );
}

/// An app item with `extra` keys at the end. `bundle_first` puts `bundleIdentifier` first.
fn app_with(id: &str, extra: &str, bundle_first: bool) -> String {
    let bundle = format!("<key>bundleIdentifier</key><string>com.example.{id}</string>");
    let display = format!("<key>displayIdentifier</key><string>com.example.{id}</string>");
    let (head, tail) = if bundle_first {
        (bundle, display)
    } else {
        (display, bundle)
    };
    format!("<dict>{head}{tail}{extra}</dict>")
}

/// Reads a dock item `d` and a page item `a` built by `before`, then by `after`.
fn reread(before: impl Fn(&str) -> String, after: impl Fn(&str) -> String) -> (Layout, Layout) {
    let mut session = None;
    let s = |f: &dyn Fn(&str) -> String| {
        format!(
            "<array><array>{}</array><array>{}{}</array></array>",
            f("d"),
            f("a"),
            app("z")
        )
    };
    let first = read(&s(&before), &mut session);
    let second = read(&s(&after), &mut session);
    (first, second)
}

fn dock_shared(a: &Layout, b: &Layout) -> bool {
    std::ptr::eq(a.dock().as_ptr(), b.dock().as_ptr())
}

fn page_shared(a: &Layout, b: &Layout) -> bool {
    Arc::ptr_eq(&a.pages()[0], &b.pages()[0])
}

fn first_keys(l: &Layout) -> (Vec<String>, Vec<String>) {
    let dock = match &l.dock()[0] {
        tidy_core::DockTile::Icon(i) => i.raw().keys().map(str::to_owned).collect(),
        other @ tidy_core::DockTile::Folder(_) => panic!("expected an icon, got {other:?}"),
    };
    let page = match &l.pages()[0].tiles()[0] {
        tidy_core::Tile::Icon(i) => i.raw().keys().map(str::to_owned).collect(),
        other => panic!("expected an icon, got {other:?}"),
    };
    (dock, page)
}

#[test]
fn byte_identical_reread_shares_dock_and_pages() {
    let a = |i: &str| app_with(i, "<key>x</key><real>0.5</real>", true);
    let (first, second) = reread(a, a);
    assert!(dock_shared(&first, &second));
    assert!(page_shared(&first, &second));
}

#[test]
fn key_order_change_is_not_reused() {
    let (first, second) = reread(|i| app_with(i, "", true), |i| app_with(i, "", false));
    assert!(
        !dock_shared(&first, &second),
        "dock keeps the new key order"
    );
    assert!(
        !page_shared(&first, &second),
        "page keeps the new key order"
    );
    assert_eq!(
        page_keys(&first),
        page_keys(&second),
        "page identity survives"
    );
    let (dock, page) = first_keys(&second);
    assert_eq!(dock, ["displayIdentifier", "bundleIdentifier"]);
    assert_eq!(page, ["displayIdentifier", "bundleIdentifier"]);
}

#[test]
fn zero_sign_change_is_not_reused() {
    let (first, second) = reread(
        |i| app_with(i, "<key>x</key><real>0.0</real>", true),
        |i| app_with(i, "<key>x</key><real>-0.0</real>", true),
    );
    assert!(!dock_shared(&first, &second));
    assert!(!page_shared(&first, &second));
}

#[test]
fn integer_signedness_change_is_not_reused() {
    // Same 64-bit pattern, read as i64 and as u64.
    let (first, second) = reread(
        |i| app_with(i, "<key>x</key><integer>-1</integer>", true),
        |i| {
            app_with(
                i,
                "<key>x</key><integer>18446744073709551615</integer>",
                true,
            )
        },
    );
    assert!(!dock_shared(&first, &second));
    assert!(!page_shared(&first, &second));
}

#[test]
fn nan_item_is_reused() {
    let a = |i: &str| app_with(i, "<key>x</key><real>nan</real>", true);
    let (first, second) = reread(a, a);
    assert!(dock_shared(&first, &second));
    assert!(page_shared(&first, &second));
    assert_eq!(first, second);
}

fn stack(element_keys_swapped: bool) -> String {
    let (k1, k2) = (
        "<key>widgetIdentifier</key><string>w</string>",
        "<key>uniqueIdentifier</key><string>e1</string>",
    );
    let el = if element_keys_swapped {
        format!("{k2}{k1}")
    } else {
        format!("{k1}{k2}")
    };
    format!(
        "<dict><key>elementType</key><string>widget</string>\
         <key>iconType</key><string>custom</string>\
         <key>displayIdentifier</key><string>00000000-0000-0000-0000-0000000000a1</string>\
         <key>gridSize</key><string>small</string>\
         <key>elements</key><array><dict>{el}</dict></array></dict>"
    )
}

#[test]
fn stack_element_key_order_change_is_not_reused() {
    let item = |swapped: bool| {
        move |i: &str| {
            if i == "a" {
                stack(swapped)
            } else {
                app_with(i, "", true)
            }
        }
    };
    let (first, second) = reread(item(false), item(true));
    assert!(dock_shared(&first, &second));
    assert!(!page_shared(&first, &second));
    let tidy_core::Tile::Widget(w) = &second.pages()[0].tiles()[0] else {
        panic!("expected a widget");
    };
    let tidy_core::WidgetBody::Stack { elements, .. } = w.body() else {
        panic!("expected a stack");
    };
    assert_eq!(
        elements[0].keys().collect::<Vec<_>>(),
        ["uniqueIdentifier", "widgetIdentifier"]
    );
}

/// A page whose only item is a bare string: decode keeps no tile for it, and the page locks.
fn bare(text: &str) -> String {
    format!(
        "<array><array/><array><string>{text}</string></array><array>{}</array></array>",
        app("z")
    )
}

#[test]
fn a_page_with_no_modeled_item_gets_a_fresh_key_when_its_content_changes() {
    let mut session = None;
    let first = read(&bare("one"), &mut session);
    let second = read(&bare("two"), &mut session);
    assert!(first.pages()[0].lock().is_some());
    assert_ne!(page_keys(&first)[0], page_keys(&second)[0]);
    assert_eq!(page_keys(&first)[1], page_keys(&second)[1]);
}

#[test]
fn a_page_with_no_modeled_item_keeps_its_key_when_its_content_is_the_same() {
    let mut session = None;
    let first = read(&bare("one"), &mut session);
    let second = read(&bare("one"), &mut session);
    assert_eq!(page_keys(&first), page_keys(&second));
}

#[test]
fn empty_folders_with_different_names_do_not_share_a_key() {
    let mut session = None;
    let first = read(&state(&[vec![empty_folder("A")]]), &mut session);
    let second = read(&state(&[vec![empty_folder("B")]]), &mut session);
    assert_ne!(folder_keys(&first), folder_keys(&second));
}
