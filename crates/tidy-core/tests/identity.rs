//! G5: folder and page keys survive a re-read only when the match is unambiguous.

mod common;

use std::sync::Arc;

use tidy_core::{FolderKey, Grid, KeyAlloc, Layout, PageKey, decode};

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

fn read(body: &str, prev: Option<&Layout>, keys: &mut KeyAlloc) -> Layout {
    decode(&xml_reply(body), Arc::new(Grid::default()), prev, keys)
        .unwrap()
        .0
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
    let l = read(&s, None, &mut KeyAlloc::new());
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
    let mut keys = KeyAlloc::new();
    let first = read(&s, None, &mut keys);
    let second = read(&s, Some(&first), &mut keys);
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
    let mut keys = KeyAlloc::new();
    let first = read(&before, None, &mut keys);
    let second = read(&after, Some(&first), &mut keys);
    assert_eq!(page_keys(&first), page_keys(&second));
    assert!(!Arc::ptr_eq(&first.pages()[0], &second.pages()[0]));
}

#[test]
fn reordered_pages_keep_keys_with_their_content() {
    let (a, b) = (apps(&names(4, "a")), apps(&names(4, "b")));
    let mut keys = KeyAlloc::new();
    let first = read(&state(&[a.clone(), b.clone()]), None, &mut keys);
    let second = read(&state(&[b, a]), Some(&first), &mut keys);
    assert_eq!(
        page_keys(&second),
        [first.pages()[1].key(), first.pages()[0].key()]
    );
}

#[test]
fn folder_keeps_key_when_renamed_or_changed_members() {
    let mut keys = KeyAlloc::new();
    let first = read(
        &state(&[vec![folder("Work", &["a", "b", "c", "d"])]]),
        None,
        &mut keys,
    );
    let renamed = read(
        &state(&[vec![folder("Office", &["a", "b", "c", "d"])]]),
        Some(&first),
        &mut keys,
    );
    assert_eq!(folder_keys(&first), folder_keys(&renamed));
    let grown = read(
        &state(&[vec![folder("Office", &["a", "b", "c", "d", "e"])]]),
        Some(&renamed),
        &mut keys,
    );
    assert_eq!(folder_keys(&first), folder_keys(&grown));
}

#[test]
fn weak_overlap_gets_a_fresh_key() {
    let mut keys = KeyAlloc::new();
    let first = read(
        &state(&[vec![folder("Work", &["a", "b", "c", "d"])]]),
        None,
        &mut keys,
    );
    let other = read(
        &state(&[vec![folder("Fun", &["a", "x", "y", "z"])]]),
        Some(&first),
        &mut keys,
    );
    assert_ne!(folder_keys(&first), folder_keys(&other));
}

#[test]
fn same_name_with_no_shared_member_is_not_reused() {
    let mut keys = KeyAlloc::new();
    let first = read(
        &state(&[vec![folder("Work", &["a", "b"])]]),
        None,
        &mut keys,
    );
    let other = read(
        &state(&[vec![folder("Work", &["x", "y"])]]),
        Some(&first),
        &mut keys,
    );
    assert_ne!(folder_keys(&first), folder_keys(&other));
}

#[test]
fn split_folder_is_ambiguous_and_neither_half_takes_the_old_key() {
    let mut keys = KeyAlloc::new();
    let first = read(
        &state(&[vec![folder("Work", &["a", "b", "c", "d"])]]),
        None,
        &mut keys,
    );
    let split = read(
        &state(&[vec![
            folder("Work", &["a", "b", "c"]),
            folder("Work", &["b", "c", "d"]),
        ]]),
        Some(&first),
        &mut keys,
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
    let mut keys = KeyAlloc::new();
    let ids = names(6, "s");
    let first = read(&state(&[apps(&ids)]), None, &mut keys);
    let split = read(
        &state(&[apps(&ids[..4]), apps(&ids[2..])]),
        Some(&first),
        &mut keys,
    );
    assert!(
        page_keys(&split)
            .iter()
            .all(|k| !page_keys(&first).contains(k))
    );
}

#[test]
fn fresh_keys_never_collide_with_reused_ones_from_another_allocator() {
    let mut a = KeyAlloc::new();
    let first = read(
        &state(&[vec![folder("A", &["a1"])], vec![app("x")]]),
        None,
        &mut a,
    );
    // A new allocator knows nothing about the keys already in `first`.
    let mut b = KeyAlloc::new();
    let second = read(
        &state(&[
            vec![folder("A", &["a1"])],
            vec![app("x")],
            vec![folder("New", &["n1"])],
        ]),
        Some(&first),
        &mut b,
    );
    let fk = folder_keys(&second);
    let pk = page_keys(&second);
    assert_eq!(
        fk.iter().collect::<std::collections::HashSet<_>>().len(),
        fk.len()
    );
    assert_eq!(
        pk.iter().collect::<std::collections::HashSet<_>>().len(),
        pk.len()
    );
}

#[test]
fn keys_of_a_removed_folder_are_not_reissued() {
    let mut keys = KeyAlloc::new();
    let first = read(&state(&[vec![folder("A", &["a1"])]]), None, &mut keys);
    let gone = read(&state(&[vec![app("x")]]), Some(&first), &mut keys);
    let back = read(
        &state(&[vec![folder("Z", &["z1"])]]),
        Some(&gone),
        &mut keys,
    );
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
    let mut keys = KeyAlloc::new();
    let first = read(&s, None, &mut keys);
    let second = read(&s, Some(&first), &mut keys);
    assert_eq!(folder_keys(&first), folder_keys(&second));
}

#[test]
fn two_identical_empty_folders_are_ambiguous() {
    let s = state(&[vec![empty_folder("Empty"), empty_folder("Empty")]]);
    let mut keys = KeyAlloc::new();
    let first = read(&s, None, &mut keys);
    let second = read(&s, Some(&first), &mut keys);
    assert!(
        folder_keys(&second)
            .iter()
            .all(|k| !folder_keys(&first).contains(k))
    );
}
