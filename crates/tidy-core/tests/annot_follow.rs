//! O§10: marks follow items across an apply-and-reread through the stable keys of the session, and
//! a mark whose target vanished is an orphan: kept, reported, never dropped. A stored set binds to
//! a new session by content, and a mark whose target is ambiguous is an orphan, never a guess.
//!
//! Every state goes through `decode` and a real `Session`, so the keys are the ones G5 hands out.

#![allow(clippy::assert_is_empty)]

mod common;

use std::sync::Arc;

use tidy_core::annot::{
    AnnotationKind, Annotations, ContextLimits, Gone, GridPt, GridRect, Note, Stroke,
};
use tidy_core::{
    Container, DisplayId, FolderKey, Grid, ItemId, MarkId, PageKey, Place, Session, Surface, Tile,
    Tone, Udid,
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
    let json = notes
        .context(s.layout(), &ContextLimits::default())
        .to_json();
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
    let ctx = notes.context(s.layout(), &ContextLimits::default());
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
            on: Surface::folder(key),
            note: None,
            tone: Tone::Note,
        })
        .unwrap();
    let on_icon = item(&mut notes, "a");
    let r = notes.resolve(s.layout());
    assert_eq!(r.get(on_icon).unwrap().at(), Surface::folder(key));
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

// ---- review r1: a stored set in a new session, and identical items across a read --------------

fn folder(name: &str, members: &[&str]) -> String {
    let apps: String = members.iter().map(|m| app(m)).collect();
    format!(
        "<dict><key>listType</key><string>folder</string><key>displayName</key><string>{name}</string>\
         <key>iconLists</key><array><array>{apps}</array></array></dict>"
    )
}

/// A session of pages given as raw XML arrays.
fn open_raw(pages: &[String]) -> Session {
    let body = format!("<array><array/>{}</array>", pages.concat());
    Session::read(
        &xml_reply(&body),
        Arc::new(Grid::default()),
        &tidy_core::Looks::new(),
    )
    .unwrap()
    .0
}

fn folder_key(s: &Session, page: usize) -> FolderKey {
    s.layout().pages()[page]
        .tiles()
        .iter()
        .find_map(|t| match t {
            Tile::Folder(f) => Some(f.key()),
            _ => None,
        })
        .unwrap()
}

fn phone() -> Udid {
    Udid::parse("00008110-001A2B3C4D5E6F70").unwrap()
}

fn whole(a: &mut Annotations, on: Surface) -> MarkId {
    a.add_user(AnnotationKind::Whole {
        on,
        note: None,
        tone: Tone::Keep,
    })
    .unwrap()
}

#[test]
fn saved_page_and_folder_marks_bind_by_content_in_a_new_session() {
    // Review r1 P1-1: the new session hands out key 1 to page B, so a stored key 1 named B.
    let page_a = format!(
        "<array>{}{}{}</array>",
        app("a"),
        app("b"),
        folder("F", &["c", "d"])
    );
    let page_b = format!(
        "<array>{}{}{}</array>",
        app("x"),
        app("y"),
        folder("G", &["z", "w"])
    );
    let s1 = open_raw(std::slice::from_ref(&page_a));
    let mut a = Annotations::new();
    let on_page = whole(&mut a, Surface::Page(s1.layout().pages()[0].key()));
    let on_folder = whole(&mut a, Surface::folder(folder_key(&s1, 0)));
    let folder_item = a
        .add_user(AnnotationKind::Item {
            item: ItemId::Folder(folder_key(&s1, 0)),
            note: None,
            tone: Tone::Move,
        })
        .unwrap();
    let json = a.to_json(&phone(), s1.layout()).unwrap();

    let s2 = open_raw(&[page_b, page_a]);
    let b = Annotations::from_json(&json, &phone(), s2.layout()).unwrap();
    let r = b.resolve(s2.layout());
    let a_key = s2.layout().pages()[1].key();
    let f_key = folder_key(&s2, 1);
    assert_ne!(
        a_key,
        s1.layout().pages()[0].key(),
        "page A has another key now"
    );
    assert_eq!(
        r.get(on_page).map(tidy_core::Resolved::at),
        Some(Surface::Page(a_key))
    );
    assert_eq!(
        r.get(on_folder).map(tidy_core::Resolved::at),
        Some(Surface::folder(f_key))
    );
    assert_eq!(
        r.get(folder_item).and_then(|x| x.covers()),
        Some(&[ItemId::Folder(f_key)][..])
    );
}

#[test]
fn a_saved_mark_whose_page_changed_is_an_orphan_until_the_page_comes_back() {
    let ab = format!("<array>{}{}</array>", app("a"), app("b"));
    let s1 = open_raw(std::slice::from_ref(&ab));
    let mut a = Annotations::new();
    let m = whole(&mut a, Surface::Page(s1.layout().pages()[0].key()));
    let json = a.to_json(&phone(), s1.layout()).unwrap();

    let mut s2 = open_raw(&[format!("<array>{}{}</array>", app("a"), app("z"))]);
    let mut b = Annotations::from_json(&json, &phone(), s2.layout()).unwrap();
    let r = b.resolve(s2.layout());
    assert_eq!(r.orphans()[0].mark(), m);
    assert_eq!(r.orphans()[0].gone(), Gone::Page);
    assert!(b.find(m).unwrap().1.kind().is_none(), "unbound");
    // Saved again, the mark keeps the signature it was read with.
    assert_eq!(b.to_json(&phone(), s2.layout()).unwrap(), json);

    // The phone has the page again: the next read binds the mark.
    let before = s2.layout().clone();
    reread_raw(&mut s2, &[ab]);
    b.follow(&before, s2.layout());
    assert_eq!(
        b.resolve(s2.layout()).get(m).map(tidy_core::Resolved::at),
        Some(Surface::Page(s2.layout().pages()[0].key()))
    );
}

/// Pages of three distinct apps each, and the same duplicate app at the end of each page whose
/// name does not end in `!`.
fn dup_pages(firsts: &[&str]) -> Vec<String> {
    let dup = app("dup");
    firsts
        .iter()
        .map(|f| {
            let (f, with_dup) = match f.strip_suffix('!') {
                Some(f) => (f, false),
                None => (*f, true),
            };
            let mut out = format!(
                "<array>{}{}{}",
                app(f),
                app(&format!("{f}2")),
                app(&format!("{f}3"))
            );
            if with_dup {
                out.push_str(&dup);
            }
            out + "</array>"
        })
        .collect()
}

fn reread_raw(s: &mut Session, pages: &[String]) {
    let body = format!("<array><array/>{}</array>", pages.concat());
    s.reread(&xml_reply(&body), Arc::new(Grid::default()))
        .unwrap();
}

#[test]
fn a_reread_keeps_a_mark_on_its_duplicate() {
    // Review r1 P1-2: three identical icons on three pages, the second marked, the first removed.
    // Decode numbers the copies again, so the old id named the third.
    let mut s = open_raw(&dup_pages(&["a", "b", "c"]));
    let second = s.layout().pages()[1].tiles()[3].id();
    assert!(matches!(second, ItemId::Anon(_)));
    let mut a = Annotations::new();
    let m = a
        .add_user(AnnotationKind::Item {
            item: second,
            note: None,
            tone: Tone::Keep,
        })
        .unwrap();
    let k2 = s.layout().pages()[1].key();
    let before = s.layout().clone();
    reread_raw(&mut s, &dup_pages(&["a!", "b", "c"]));
    assert_eq!(s.layout().pages()[1].key(), k2);
    a.follow(&before, s.layout());
    let r = a.resolve(s.layout());
    assert_eq!(
        r.get(m).map(tidy_core::Resolved::at),
        Some(Surface::Page(k2))
    );
    assert_eq!(
        r.get(m).and_then(|x| x.covers()),
        Some(&[s.layout().pages()[1].tiles()[3].id()][..])
    );
}

#[test]
fn a_reread_that_leaves_two_copies_on_the_page_orphans_the_mark() {
    // Two identical icons on page 2, the second marked; the phone drops page 1's copy and adds a
    // third on page 2. Which of page 2's copies is the marked one is not known.
    let dup = app("dup");
    let with_dups = |f: &str, n: usize| {
        format!(
            "<array>{}{}{}</array>",
            app(f),
            app(&format!("{f}2")),
            dup.repeat(n)
        )
    };
    let mut s = open_raw(&[with_dups("a", 1), with_dups("b", 2)]);
    let marked = s.layout().pages()[1].tiles()[3].id();
    let mut a = Annotations::new();
    let m = a
        .add_user(AnnotationKind::Item {
            item: marked,
            note: None,
            tone: Tone::Keep,
        })
        .unwrap();
    let before = s.layout().clone();
    reread_raw(&mut s, &[with_dups("a", 0), with_dups("b", 3)]);
    a.follow(&before, s.layout());
    let r = a.resolve(s.layout());
    assert!(r.is_orphan(m));
    assert_eq!(r.orphans()[0].gone(), Gone::Ambiguous);
}

#[test]
fn an_unchanged_reread_keeps_marks_on_duplicates() {
    let dup = app("dup");
    let pages = [format!("<array>{}{dup}{dup}</array>", app("a"))];
    let mut s = open_raw(&pages);
    let ids: Vec<ItemId> = s.layout().pages()[0].tiles()[1..]
        .iter()
        .map(Tile::id)
        .collect();
    let mut a = Annotations::new();
    let marks: Vec<MarkId> = ids
        .iter()
        .map(|i| {
            a.add_user(AnnotationKind::Item {
                item: i.clone(),
                note: None,
                tone: Tone::Note,
            })
            .unwrap()
        })
        .collect();
    let before = s.layout().clone();
    reread_raw(&mut s, &pages);
    a.follow(&before, s.layout());
    let r = a.resolve(s.layout());
    for (m, i) in marks.iter().zip(&ids) {
        assert_eq!(
            r.get(*m).and_then(|x| x.covers()),
            Some(std::slice::from_ref(i))
        );
    }
}

#[test]
fn a_taken_mark_goes_back_with_its_id_and_its_layer() {
    // Review r2 P1-1: an undo of a removal made a new mark in the user's layer, so a second undo
    // (of the mark's first adding) found nothing to take back, and an assistant mark came back as
    // the person's.
    let mut a = Annotations::new();
    let first = item(&mut a, "a");
    let ai = a
        .add_assistant(
            AnnotationKind::Item {
                item: id("b"),
                note: None,
                tone: Tone::Move,
            },
            None,
        )
        .unwrap();
    let last = item(&mut a, "c");
    let taken = a.take(first).unwrap();
    assert_eq!(taken.layer(), Annotations::USER);
    let taken_ai = a.take(ai).unwrap();
    assert_eq!(taken_ai.layer(), Annotations::ASSISTANT);
    assert_eq!(a.put_back(taken_ai), Ok(ai));
    assert_eq!(a.put_back(taken), Ok(first));
    let user: Vec<MarkId> = a
        .layer(Annotations::USER)
        .unwrap()
        .marks()
        .iter()
        .map(tidy_core::annot::Annotation::id)
        .collect();
    assert_eq!(user, [first, last], "back in id order");
    assert_eq!(
        a.find(ai).map(|(l, _)| l.id()),
        Some(Annotations::ASSISTANT)
    );
    assert!(a.remove(first).is_some(), "the id names it again");
}

#[test]
fn a_taken_mark_does_not_go_back_to_a_retired_layer_or_over_its_own_id() {
    let mut a = Annotations::new();
    let proposal = tidy_core::annot::ProposalId::from_bytes([7; 32]);
    let m = a
        .add_assistant(
            AnnotationKind::Item {
                item: id("a"),
                note: None,
                tone: Tone::Note,
            },
            Some(proposal),
        )
        .unwrap();
    let taken = a.take(m).unwrap();
    a.add_assistant(
        AnnotationKind::Item {
            item: id("b"),
            note: None,
            tone: Tone::Note,
        },
        Some(proposal),
    )
    .unwrap();
    a.retire_proposal(&proposal);
    let before = a.clone();
    assert_eq!(
        a.put_back(taken.clone()),
        Err(tidy_core::annot::AnnotError::NoSuchLayer)
    );
    assert_eq!(a, before, "unchanged");

    let mut b = Annotations::new();
    let m = item(&mut b, "a");
    let copy = b.take(m).unwrap();
    assert_eq!(b.put_back(copy.clone()), Ok(m));
    assert_eq!(b.put_back(copy), Err(tidy_core::annot::AnnotError::IdInUse));
}

#[test]
fn a_taken_mark_follows_a_reread_to_its_own_duplicate() {
    // Review r2 P1-1: a mark taken before a reread went back with its old anon id, which the
    // reread gave to another copy.
    let mut s = open_raw(&dup_pages(&["a", "b", "c"]));
    let second = s.layout().pages()[1].tiles()[3].id();
    let mut a = Annotations::new();
    let m = a
        .add_user(AnnotationKind::Item {
            item: second,
            note: None,
            tone: Tone::Keep,
        })
        .unwrap();
    let mut taken = vec![a.take(m).unwrap()];
    let before = s.layout().clone();
    reread_raw(&mut s, &dup_pages(&["a!", "b", "c"]));
    a.follow(&before, s.layout());
    Annotations::follow_taken(&mut taken, &before, s.layout());
    a.put_back(taken.pop().unwrap()).unwrap();
    let r = a.resolve(s.layout());
    assert_eq!(
        r.get(m).and_then(|x| x.covers()),
        Some(&[s.layout().pages()[1].tiles()[3].id()][..]),
        "on the second page's copy, as before"
    );
}

#[test]
fn a_taken_mark_whose_duplicate_is_ambiguous_goes_back_as_an_orphan() {
    let dup = app("dup");
    let with_dups = |f: &str, n: usize| {
        format!(
            "<array>{}{}{}</array>",
            app(f),
            app(&format!("{f}2")),
            dup.repeat(n)
        )
    };
    let mut s = open_raw(&[with_dups("a", 1), with_dups("b", 2)]);
    let marked = s.layout().pages()[1].tiles()[3].id();
    let mut a = Annotations::new();
    let m = a
        .add_user(AnnotationKind::Item {
            item: marked,
            note: None,
            tone: Tone::Keep,
        })
        .unwrap();
    let mut taken = vec![a.take(m).unwrap()];
    let before = s.layout().clone();
    reread_raw(&mut s, &[with_dups("a", 0), with_dups("b", 3)]);
    Annotations::follow_taken(&mut taken, &before, s.layout());
    a.put_back(taken.pop().unwrap()).unwrap();
    let r = a.resolve(s.layout());
    assert!(r.is_orphan(m), "never on another copy");
    assert_eq!(r.orphans()[0].gone(), Gone::Ambiguous);
}
