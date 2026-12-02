//! O§10: marks follow items across an apply-and-reread through the stable keys of the session, and
//! a mark whose target vanished is an orphan: kept, reported, never dropped.
//!
//! Every state goes through `decode` and a real `Session`, so the keys are the ones G5 hands out.

#![allow(clippy::assert_is_empty)]

mod common;

use std::sync::Arc;

use tidy_core::annot::{AnnotationKind, Annotations, Gone, GridPt, GridRect, Note, Stroke};
use tidy_core::{
    Container, DisplayId, Grid, ItemId, MarkId, PageKey, Place, Session, Surface, Tile, Tone,
};

use common::xml_reply;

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

fn keys(s: &Session) -> Vec<PageKey> {
    s.layout().pages().iter().map(|p| p.key()).collect()
}

fn pt(x: f32, y: f32) -> GridPt {
    GridPt::new(x, y).unwrap()
}

fn item(a: &mut Annotations, name: &str) -> MarkId {
    a.add_user(AnnotationKind::Item {
        item: id(name),
        note: None,
        tone: Tone::Note,
    })
    .unwrap()
}

fn page_mark(a: &mut Annotations, page: PageKey) -> MarkId {
    a.add_user(AnnotationKind::Whole {
        on: Surface::Page(page),
        note: Some(Note::new("this page").unwrap()),
        tone: Tone::Keep,
    })
    .unwrap()
}

#[test]
fn marks_follow_a_reread_that_reorders_a_page() {
    let mut s = open(&[&["a", "b", "c"], &["d", "e"]]);
    let k = keys(&s);
    let mut notes = Annotations::new();
    let on_item = item(&mut notes, "b");
    let on_page = page_mark(&mut notes, k[1]);
    // The phone put "c" first on page 1.
    reread(&mut s, &[&["c", "a", "b"], &["d", "e"]]);
    assert_eq!(keys(&s), k, "same members, same keys");
    let r = notes.resolve(s.layout());
    assert!(r.orphans().is_empty());
    assert_eq!(r.get(on_item).unwrap().at(), Surface::Page(k[0]));
    assert_eq!(r.get(on_page).unwrap().at(), Surface::Page(k[1]));
}

#[test]
fn an_item_mark_follows_the_item_to_another_page() {
    let mut s = open(&[&["a", "b", "c"], &["d", "e"]]);
    let k = keys(&s);
    let mut notes = Annotations::new();
    let m = item(&mut notes, "c");
    reread(&mut s, &[&["a", "b"], &["d", "e", "c"]]);
    let r = notes.resolve(s.layout());
    assert_eq!(r.get(m).unwrap().at(), Surface::Page(k[1]));
}

#[test]
fn a_draft_edit_moves_the_mark_with_the_item() {
    let mut s = open(&[&["a", "b"], &["c"]]);
    let k = keys(&s);
    let mut notes = Annotations::new();
    let m = item(&mut notes, "a");
    s.move_item(
        &id("a"),
        Place {
            container: Container::Page(k[1]),
            index: 0,
        },
    )
    .unwrap();
    assert_eq!(
        notes.resolve(s.layout()).get(m).unwrap().at(),
        Surface::Page(k[1]),
        "against the draft"
    );
    assert_eq!(
        notes.resolve(s.base()).get(m).unwrap().at(),
        Surface::Page(k[0]),
        "against the phone"
    );
    assert!(s.undo());
    assert_eq!(
        notes.resolve(s.layout()).get(m).unwrap().at(),
        Surface::Page(k[0])
    );
}

#[test]
fn a_page_that_swaps_places_keeps_its_mark() {
    let mut s = open(&[&["a", "b"], &["c", "d"]]);
    let k = keys(&s);
    let mut notes = Annotations::new();
    let m = page_mark(&mut notes, k[0]);
    reread(&mut s, &[&["c", "d"], &["a", "b"]]);
    let after = keys(&s);
    assert_eq!(after, [k[1], k[0]], "the keys went with the content");
    let r = notes.resolve(s.layout());
    assert_eq!(r.get(m).unwrap().at(), Surface::Page(k[0]));
    let json = notes.context(s.layout()).to_json();
    assert!(
        json.contains(r#""on":"page 2""#),
        "now the second page: {json}"
    );
}

#[test]
fn a_page_with_new_content_gets_a_new_key_and_its_mark_is_orphaned() {
    let mut s = open(&[&["a", "b"], &["c", "d"]]);
    let k = keys(&s);
    let mut notes = Annotations::new();
    let m = page_mark(&mut notes, k[1]);
    let on_gone_item = item(&mut notes, "c");
    let stroke = notes
        .add_user(AnnotationKind::Stroke(
            Stroke::new(Surface::Page(k[1]), &[pt(0.5, 0.5), pt(2.5, 0.5)], false).unwrap(),
        ))
        .unwrap();
    // The phone's second page holds other apps: no member overlap.
    reread(&mut s, &[&["a", "b"], &["x", "y"]]);
    assert_ne!(keys(&s)[1], k[1], "a fresh key, never the old one");
    let r = notes.resolve(s.layout());
    for gone in [m, on_gone_item, stroke] {
        assert!(r.is_orphan(gone), "{gone}");
    }
    let by = |mark| {
        r.orphans()
            .iter()
            .find(|o| o.mark() == mark)
            .unwrap()
            .gone()
    };
    assert_eq!(by(m), Gone::Page);
    assert_eq!(by(stroke), Gone::Page);
    assert_eq!(by(on_gone_item), Gone::Item);
    assert_eq!(notes.len(), 3, "kept in their layer, not dropped");
    let ctx = notes.context(s.layout());
    assert_eq!((ctx.marks(), ctx.orphans()), (0, 3), "and reported");
}

#[test]
fn a_mark_on_a_dissolved_folder_is_orphaned_and_its_items_follow() {
    let mut s = open(&[&["a", "b", "c", "d"]]);
    s.create_folder(&id("a"), &id("b"), "One").unwrap();
    let key = s.layout().pages()[0]
        .tiles()
        .iter()
        .find_map(|t| match t {
            Tile::Folder(f) => Some(f.key()),
            _ => None,
        })
        .expect("a folder");
    let mut notes = Annotations::new();
    let on_folder = notes
        .add_user(AnnotationKind::Whole {
            on: Surface::Folder(key),
            note: None,
            tone: Tone::Note,
        })
        .unwrap();
    let on_icon = item(&mut notes, "a");
    let r = notes.resolve(s.layout());
    assert_eq!(r.get(on_icon).unwrap().at(), Surface::Folder(key));
    s.dissolve_folder(key).unwrap();
    let r = notes.resolve(s.layout());
    assert!(r.is_orphan(on_folder));
    assert_eq!(r.get(on_icon).unwrap().at(), Surface::Page(keys(&s)[0]));
}

#[test]
fn a_region_covers_what_is_there_now() {
    let mut s = open(&[&["a", "b", "c", "d"]]);
    let k = keys(&s)[0];
    let mut notes = Annotations::new();
    let m = notes
        .add_user(AnnotationKind::Region {
            on: Surface::Page(k),
            rect: GridRect::new(0.0, 0.0, 2.0, 1.0).unwrap(),
            note: None,
            tone: Tone::Move,
        })
        .unwrap();
    let covers = |s: &Session| {
        notes
            .resolve(s.layout())
            .get(m)
            .unwrap()
            .covers()
            .unwrap()
            .to_vec()
    };
    assert_eq!(covers(&s), [id("a"), id("b")]);
    s.move_item(
        &id("d"),
        Place {
            container: Container::Page(k),
            index: 0,
        },
    )
    .unwrap();
    assert_eq!(
        covers(&s),
        [id("d"), id("a")],
        "the region stays, the icons move"
    );
}
