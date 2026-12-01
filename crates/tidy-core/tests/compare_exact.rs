//! `compare` on content decode does not fully model (O§6): such a container compares by its
//! exact raw content, in order, and no tolerance applies to it. Also the id count behind G8 and
//! C7, and widgets that share a display id. Layouts come from the real decoder through
//! `common::xml`. Synthetic ids only.
//!
//! Each test makes `expect` differ from `before` (an app moves to the last page), so a wrong
//! read is never `Unchanged` by accident.

mod common;

use plist::Value;
use tidy_core::{DisplayId, ReadbackPolicy, Site, Tolerance, Verdict, WriteFacts};

use common::judge::judge;
use common::xml::{It, Spec, app, apps, clip, dict, raw, s, value, widget_with};

fn spec(dock: Vec<It>, first: Vec<It>) -> Spec {
    Spec::new(dock, vec![first, apps(&["p1"])])
}

/// `before` holds `first` and `a9` on page 0. The write moves `a9` to the end of page 1.
fn before_and_expect(dock: Vec<It>, first: Vec<It>) -> (Spec, Spec) {
    let mut b = spec(dock.clone(), first.clone());
    b.pages[0].push(app("a9"));
    let mut e = spec(dock, first);
    e.pages[1].push(app("a9"));
    (b, e)
}

fn run(read: &Spec, expect: &Spec, before: &Spec) -> Verdict {
    judge(
        &read.reply(),
        &expect.reply(),
        &before.reply(),
        &WriteFacts::default(),
        &ReadbackPolicy::default(),
    )
}

fn mismatch_sites(v: &Verdict) -> Vec<Site> {
    match v {
        Verdict::Mismatch(m) => m.iter().map(|m| m.at).collect(),
        other => panic!("expected a mismatch, got {other:?}"),
    }
}

fn bare(id: &str) -> Value {
    s(id)
}

fn app_v(n: &str) -> Value {
    value(&app(n))
}

fn folder_v(pages: Vec<Value>) -> It {
    raw(dict(vec![
        ("displayName", s("F")),
        ("listType", s("folder")),
        ("iconLists", Value::Array(pages)),
    ]))
}

/// A widget-like entry, as it would sit in a folder or the dock.
fn widget_v(size: &str, selected: &str) -> Value {
    dict(vec![
        ("elementType", s("widget")),
        ("iconType", s("custom")),
        ("displayIdentifier", s("widget.w")),
        ("gridSize", s(size)),
        ("userSelectedElementIdentifier", s(selected)),
    ])
}

/// Run the read built from `read_first` against the target built from `first`.
fn page0(first: Vec<It>, read_first: Vec<It>) -> Verdict {
    let (b, e) = before_and_expect(apps(&["d1"]), first);
    let mut r = e.clone();
    r.pages[0] = read_first;
    run(&r, &e, &b)
}

// ---- unmodeled content is exact, in order ---------------------------------------------------

#[test]
fn order_of_an_unmodeled_entry_in_a_folder_counts() {
    let f = |p: Vec<Value>| folder_v(vec![Value::Array(p)]);
    let v = page0(
        vec![f(vec![app_v("f1"), bare("x")])],
        vec![f(vec![bare("x"), app_v("f1")])],
    );
    assert_eq!(mismatch_sites(&v), [Site::Page(0)]);
}

#[test]
fn order_of_an_unmodeled_entry_on_a_page_counts() {
    let v = page0(
        vec![app("l1"), raw(bare("x")), app("l2")],
        vec![raw(bare("x")), app("l1"), app("l2")],
    );
    assert_eq!(mismatch_sites(&v), [Site::Page(0)]);
}

#[test]
fn order_of_an_unmodeled_entry_in_the_dock_counts() {
    let (b, e) = before_and_expect(vec![app("d1"), raw(bare("x"))], apps(&["l1"]));
    let mut r = e.clone();
    r.dock = vec![raw(bare("x")), app("d1")];
    assert_eq!(mismatch_sites(&run(&r, &e, &b)), [Site::Dock]);
}

#[test]
fn the_slot_of_an_empty_folder_page_counts() {
    let empty = || Value::Array(vec![]);
    // `[[], [A]]`: an empty folder page, then A. `[[A, []]]`: one page, A and an empty list.
    let v = page0(
        vec![folder_v(vec![empty(), Value::Array(vec![app_v("f1")])])],
        vec![folder_v(vec![Value::Array(vec![app_v("f1"), empty()])])],
    );
    assert_eq!(mismatch_sites(&v), [Site::Page(0)]);
    let v = page0(
        vec![folder_v(vec![empty(), Value::Array(vec![app_v("f1")])])],
        vec![folder_v(vec![Value::Array(vec![app_v("f1")]), empty()])],
    );
    assert_eq!(mismatch_sites(&v), [Site::Page(0)]);
}

#[test]
fn a_page_of_one_unmodeled_entry_is_not_an_empty_page() {
    let (b, e) = before_and_expect(apps(&["d1"]), vec![raw(bare("x"))]);
    let mut r = e.clone();
    r.pages[0] = vec![];
    assert!(mismatch_sites(&run(&r, &e, &b)).contains(&Site::PageCount {
        expected: 2,
        actual: 1
    }));
}

#[test]
fn the_same_unmodeled_content_matches() {
    let first = vec![
        folder_v(vec![Value::Array(vec![app_v("f1"), bare("x")])]),
        raw(bare("y")),
    ];
    let (b, e) = before_and_expect(vec![app("d1"), raw(bare("z"))], first);
    assert!(run(&e.clone(), &e, &b).holds_target());
}

#[test]
fn a_widget_like_entry_in_a_folder_keeps_its_size_and_selection() {
    let f = |w: Value| folder_v(vec![Value::Array(vec![app_v("f1"), w])]);
    for read in [widget_v("large", "x"), widget_v("small", "y")] {
        let v = page0(vec![f(widget_v("small", "x"))], vec![f(read)]);
        assert_eq!(mismatch_sites(&v), [Site::Page(0)]);
    }
}

#[test]
fn a_widget_like_entry_in_the_dock_keeps_its_size_and_selection() {
    let (b, e) = before_and_expect(vec![app("d1"), raw(widget_v("small", "x"))], apps(&["l1"]));
    for read in [widget_v("large", "x"), widget_v("small", "y")] {
        let mut r = e.clone();
        r.dock[1] = raw(read);
        assert_eq!(mismatch_sites(&run(&r, &e, &b)), [Site::Dock]);
    }
}

#[test]
fn an_opaque_tile_is_compared_exactly_and_a_stray_beside_it_is_still_a_stray() {
    let predictions = |selected: &str| {
        raw(dict(vec![
            ("elementType", s("appPredictions")),
            ("displayIdentifier", s("opaque.p")),
            ("gridSize", s("small")),
            ("userSelectedElementIdentifier", s(selected)),
        ]))
    };
    // A changed field of the opaque tile.
    let v = page0(
        vec![predictions("x"), app("l1")],
        vec![predictions("y"), app("l1")],
    );
    assert_eq!(mismatch_sites(&v), [Site::Page(0)]);
    // A stray web clip next to it: the transform's precondition does not look at neighbours.
    let v = page0(
        vec![predictions("x"), app("l1")],
        vec![predictions("x"), app("l1"), clip("new")],
    );
    let Verdict::Match { tolerated, .. } = &v else {
        panic!("{v:?}");
    };
    assert_eq!(
        tolerated,
        &[Tolerance::WebClipsAdded(vec![
            DisplayId::parse("clip.new").unwrap()
        ])]
    );
}

// ---- G8 and C7 count every id the raw tree holds ------------------------------------------

/// Page 0 is locked by a bare string `id` that every layout holds. The read adds `stray` to
/// page 1, whose id is that string.
fn stray_beside_a_bare_string(id: &str, stray: It) -> Verdict {
    let (b, e) = before_and_expect(apps(&["d1"]), vec![raw(bare(id)), app("l1")]);
    let mut r = e.clone();
    r.pages[1].push(stray);
    run(&r, &e, &b)
}

#[test]
fn g8_a_clip_whose_id_is_a_bare_string_elsewhere_is_not_new() {
    let v = stray_beside_a_bare_string("clip.old", clip("old"));
    assert_eq!(mismatch_sites(&v), [Site::Page(1)]);
}

#[test]
fn c7_an_app_whose_id_is_a_bare_string_elsewhere_is_not_new() {
    let v = stray_beside_a_bare_string("com.example.n1", app("n1"));
    assert_eq!(mismatch_sites(&v), [Site::Page(1)]);
}

// ---- widgets that share a display id -------------------------------------------------------

#[test]
fn two_widgets_with_one_display_id_and_conflicting_ids_are_inconclusive() {
    let w = |unique: Option<&str>| widget_with("w", "small", unique, None);
    let v = page0(
        vec![w(Some("a")), w(None), app("l1")],
        vec![w(None), w(Some("b")), app("l1")],
    );
    assert!(matches!(v, Verdict::Inconclusive { .. }), "{v:?}");
    // Even when one side knows every id the other knows: the display id repeats, so which
    // widget lost its id is a guess.
    let v = page0(
        vec![w(Some("a")), w(Some("c")), app("l1")],
        vec![w(Some("a")), w(None), app("l1")],
    );
    assert!(matches!(v, Verdict::Inconclusive { .. }), "{v:?}");
    // Equal widgets with one display id are interchangeable: no guess.
    let v = page0(
        vec![w(Some("a")), w(Some("a")), app("l1")],
        vec![w(Some("a")), w(Some("a")), app("l1")],
    );
    assert!(v.holds_target(), "{v:?}");
}
