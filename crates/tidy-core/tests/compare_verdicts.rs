//! Golden verdicts for `compare` (O§6, O§13 invariant 7, PR 3), one test per rule and, for
//! each tolerance, one test per condition that must turn it off. Layouts come from the real
//! decoder through `common::xml`. Synthetic ids only.
//!
//! Names: `before` is the read before the write, `expect` the target, `read` the readback.
//! A test that wants `Match` makes `expect` differ from `before` in a way outside every
//! tolerance (an app moved away), because a read that a tolerance cannot tell from `before` is
//! `Unchanged` or `Inconclusive` (G9).
#![allow(clippy::many_single_char_names)]

mod common;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use plist::Value;
use tidy_core::{
    AddedApps, BundleId, DecodeError, DisplayId, Grid, ItemId, Looks, Mismatch, PageKey,
    PitfallHint, ReadbackPolicy, Session, Site, Tolerance, Unproven, Unverifiable, Verdict,
    WriteFacts, canon, fingerprint,
};

use common::judge::{Judge, judge};
use common::xml::{
    It, Spec, app, apps, clip, dict, folder, off, raw, s, stack, value, web_app, widget,
    widget_with,
};

fn bid(n: &str) -> BundleId {
    BundleId::parse(&format!("com.example.{n}")).unwrap()
}

fn did(s: &str) -> DisplayId {
    DisplayId::parse(s).unwrap()
}

fn facts(ignored: &[&str], inventory: &[&str]) -> WriteFacts {
    WriteFacts::new(
        ignored.iter().map(|n| bid(n)),
        inventory.iter().map(|n| bid(n)),
    )
}

fn dock() -> Vec<It> {
    apps(&["d1", "d2", "d3"])
}

fn spec(pages: Vec<Vec<It>>) -> Spec {
    Spec::new(dock(), pages)
}

fn run(read: &Spec, expect: &Spec, before: &Spec, f: &WriteFacts) -> Verdict {
    run_with(read, expect, before, f, ReadbackPolicy::default())
}

fn run_with(
    read: &Spec,
    expect: &Spec,
    before: &Spec,
    f: &WriteFacts,
    p: ReadbackPolicy,
) -> Verdict {
    judge(&read.reply(), &expect.reply(), &before.reply(), f, &p)
}

fn tolerated(v: &Verdict) -> &[Tolerance] {
    match v {
        Verdict::Match { tolerated, .. } | Verdict::Inconclusive { tolerated, .. } => tolerated,
        other => panic!("expected a match, got {other:?}"),
    }
}

/// The tolerances and the unverifiable properties of a `Match`.
fn matched(v: &Verdict) -> (Vec<Tolerance>, Vec<Unverifiable>) {
    match v {
        Verdict::Match {
            tolerated,
            unverified,
            ..
        } => (tolerated.clone(), unverified.clone()),
        other => panic!("expected a match, got {other:?}"),
    }
}

fn mismatches(v: &Verdict) -> &[Mismatch] {
    match v {
        Verdict::Mismatch(m) => m,
        other => panic!("expected a mismatch, got {other:?}"),
    }
}

fn hints(v: &Verdict) -> Vec<PitfallHint> {
    mismatches(v).iter().filter_map(|m| m.hint).collect()
}

/// The base of most tests: three pages. The write moves `a4` from page 0 to the end of page 1.
fn before() -> Spec {
    spec(vec![apps(&["a1", "a2", "a3", "a4"]), {
        let mut p = apps(&["b1", "b2"]);
        p.push(folder("F", &[&["f1", "f2"]]));
        p
    }])
}

fn expect() -> Spec {
    spec(vec![apps(&["a1", "a2", "a3"]), {
        let mut p = apps(&["b1", "b2"]);
        p.push(folder("F", &[&["f1", "f2"]]));
        p.push(app("a4"));
        p
    }])
}

fn none() -> WriteFacts {
    WriteFacts::default()
}

// ---- the order of the checks ---------------------------------------------------------------

#[test]
fn exact_read_is_a_match_with_no_tolerance() {
    let v = run(&expect(), &expect(), &before(), &none());
    assert_eq!(matched(&v), (vec![], vec![Unverifiable::HiddenPages]));
}

#[test]
fn exact_read_matches_even_when_before_is_the_target() {
    // A plan that changes nothing: the phone holds the target, and also `before`.
    let v = run(&before(), &before(), &before(), &none());
    assert!(matches!(v, Verdict::Match { ref tolerated, .. } if tolerated.is_empty()));
}

#[test]
fn read_equal_to_before_is_unchanged() {
    assert_eq!(
        run(&before(), &expect(), &before(), &none()),
        Verdict::Unchanged
    );
}

#[test]
fn unchanged_is_checked_before_tolerances() {
    // G9. The plan swaps two widgets. A read equal to `before` is within the reflow tolerance of
    // the target, but it is `before`: the write did not land.
    let b = spec(vec![vec![
        app("a1"),
        widget("w1", "small"),
        widget("w2", "small"),
    ]]);
    let e = spec(vec![vec![
        app("a1"),
        widget("w2", "small"),
        widget("w1", "small"),
    ]]);
    assert_eq!(run(&b, &e, &b, &none()), Verdict::Unchanged);
}

#[test]
fn unchanged_ignores_session_keys_but_not_an_empty_page() {
    // A reply decoded twice gets new page keys: still `Unchanged`.
    assert_eq!(
        run(&before(), &expect(), &before(), &none()),
        Verdict::Unchanged
    );
    // `Unchanged` is exact. An extra `[]` page is not `before`, and the transforms cannot make it
    // the target: a mismatch, never a match.
    let mut r = before();
    r.pages.push(vec![]);
    assert!(matches!(
        run(&r, &expect(), &before(), &none()),
        Verdict::Mismatch(_)
    ));
}

// ---- holds_target: the gate for `Session::readback_after_apply` ----------------------------

#[test]
fn only_match_holds_the_target() {
    let exact = run(&expect(), &expect(), &before(), &none());
    assert!(exact.holds_target());

    let mut stray = expect();
    stray.pages[0].push(clip("c9"));
    let tolerated = run(&stray, &expect(), &before(), &none());
    assert!(matches!(tolerated, Verdict::Match { .. }));
    assert!(tolerated.holds_target());

    assert!(!run(&before(), &expect(), &before(), &none()).holds_target());

    let b = spec(vec![vec![
        app("a1"),
        widget("w1", "small"),
        widget("w2", "small"),
    ]]);
    let e = spec(vec![vec![
        app("a1"),
        widget("w2", "small"),
        widget("w1", "small"),
    ]]);
    let mut r = b.clone();
    r.pages[0].push(clip("c9"));
    let inconclusive = run(&r, &e, &b, &none());
    assert!(matches!(inconclusive, Verdict::Inconclusive { .. }));
    assert!(!inconclusive.holds_target());

    let mut wrong = expect();
    wrong.pages[0].swap(0, 1);
    assert!(!run(&wrong, &expect(), &before(), &none()).holds_target());
}

// ---- G9: a tolerance is not evidence the write landed --------------------------------------

#[test]
fn before_also_within_tolerance_is_inconclusive() {
    // `before` is within the reflow tolerance of the target. A read that is `before` plus a
    // stray web clip is within the tolerances too, so it proves nothing. Keep polling.
    let b = spec(vec![vec![
        app("a1"),
        widget("w1", "small"),
        widget("w2", "small"),
    ]]);
    let e = spec(vec![vec![
        app("a1"),
        widget("w2", "small"),
        widget("w1", "small"),
    ]]);
    let mut r = b.clone();
    r.pages[0].push(clip("c9"));
    let v = run(&r, &e, &b, &none());
    assert_eq!(
        v,
        Verdict::Inconclusive {
            tolerated: vec![
                Tolerance::WidgetsReflowed {
                    page: 0,
                    ids: vec![did("widget.w2"), did("widget.w1")],
                },
                Tolerance::WebClipsAdded(vec![did("clip.c9")]),
            ],
            reason: Unproven::BeforeToo,
        }
    );
}

#[test]
fn a_no_op_plan_with_a_stray_clip_is_inconclusive() {
    let mut r = before();
    r.pages[0].push(clip("c9"));
    let v = run(&r, &before(), &before(), &none());
    assert!(matches!(v, Verdict::Inconclusive { .. }), "{v:?}");
}

#[test]
fn tolerance_counts_when_before_is_outside_it() {
    // Same stray clip, but the target differs from `before` by a move: the read shows the move.
    let mut r = expect();
    r.pages[0].push(clip("c9"));
    let v = run(&r, &expect(), &before(), &none());
    assert_eq!(
        matched(&v),
        (
            vec![Tolerance::WebClipsAdded(vec![did("clip.c9")])],
            vec![Unverifiable::HiddenPages]
        )
    );
}

// ---- P25: widgets reflowed ----------------------------------------------------------------

fn reflow_before() -> Spec {
    spec(vec![
        vec![
            app("a1"),
            app("a2"),
            app("a3"),
            app("x"),
            widget("w1", "small"),
            widget("w2", "small"),
        ],
        vec![app("p1")],
    ])
}

fn reflow_expect() -> Spec {
    spec(vec![
        vec![
            app("a1"),
            widget("w1", "small"),
            app("a2"),
            widget("w2", "small"),
            app("a3"),
        ],
        vec![app("p1"), app("x")],
    ])
}

#[test]
fn widgets_that_sit_elsewhere_on_their_page_are_inconclusive() {
    // Where SpringBoard puts a widget is inferred, not measured (P25): the pairing holds, but a
    // moved widget proves nothing.
    let r = spec(vec![
        vec![
            app("a1"),
            app("a2"),
            app("a3"),
            widget("w1", "small"),
            widget("w2", "small"),
        ],
        vec![app("p1"), app("x")],
    ]);
    let v = run(&r, &reflow_expect(), &reflow_before(), &none());
    assert_eq!(
        v,
        Verdict::Inconclusive {
            tolerated: vec![Tolerance::WidgetsReflowed {
                page: 0,
                ids: vec![did("widget.w1"), did("widget.w2")],
            }],
            reason: Unproven::WidgetsMoved,
        }
    );
}

#[test]
fn reflow_fails_when_a_non_widget_item_moves() {
    let r = spec(vec![
        vec![
            app("a2"),
            app("a1"),
            app("a3"),
            widget("w1", "small"),
            widget("w2", "small"),
        ],
        vec![app("p1"), app("x")],
    ]);
    let v = run(&r, &reflow_expect(), &reflow_before(), &none());
    assert_eq!(mismatches(&v).len(), 1);
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

#[test]
fn reflow_fails_when_a_widget_is_missing() {
    let r = spec(vec![
        vec![app("a1"), app("a2"), app("a3"), widget("w1", "small")],
        vec![app("p1"), app("x")],
    ]);
    let v = run(&r, &reflow_expect(), &reflow_before(), &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

#[test]
fn reflow_fails_when_a_widget_changes_size() {
    let r = spec(vec![
        vec![
            app("a1"),
            app("a2"),
            app("a3"),
            widget("w1", "small"),
            widget("w2", "medium"),
        ],
        vec![app("p1"), app("x")],
    ]);
    let v = run(&r, &reflow_expect(), &reflow_before(), &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

#[test]
fn reflow_does_not_cross_pages() {
    let r = spec(vec![
        vec![app("a1"), app("a2"), app("a3"), widget("w1", "small")],
        vec![app("p1"), app("x"), widget("w2", "small")],
    ]);
    let v = run(&r, &reflow_expect(), &reflow_before(), &none());
    let at: Vec<Site> = mismatches(&v).iter().map(|m| m.at).collect();
    assert_eq!(at, vec![Site::Page(0), Site::Page(1)]);
}

// ---- P26: single widget id ----------------------------------------------------------------

fn id_before() -> Spec {
    spec(vec![
        vec![app("a1"), app("a2"), widget("w1", "small")],
        vec![app("p1")],
    ])
}

fn id_expect(unique: Option<&str>) -> Spec {
    spec(vec![
        vec![app("a1"), widget_with("w1", "small", unique, None)],
        vec![app("p1"), app("a2")],
    ])
}

fn id_read(unique: Option<&str>, selected: Option<&str>) -> Spec {
    spec(vec![
        vec![app("a1"), widget_with("w1", "small", unique, selected)],
        vec![app("p1"), app("a2")],
    ])
}

#[test]
fn a_missing_widget_id_in_the_read_is_tolerated() {
    let v = run(
        &id_read(None, None),
        &id_expect(Some("u1")),
        &id_before(),
        &none(),
    );
    assert_eq!(
        tolerated(&v),
        &[Tolerance::SingleWidgetIdMissing(vec![did("widget.w1")])]
    );
    assert!(v.holds_target());
}

#[test]
fn a_missing_widget_id_in_the_target_is_tolerated() {
    let v = run(
        &id_read(Some("u1"), None),
        &id_expect(None),
        &id_before(),
        &none(),
    );
    assert_eq!(
        tolerated(&v),
        &[Tolerance::SingleWidgetIdMissing(vec![did("widget.w1")])]
    );
}

#[test]
fn the_selection_stands_in_for_a_missing_widget_id() {
    // RJ: the id of a single widget is `uniqueIdentifier`, else the selection. Same id: ok.
    let v = run(
        &id_read(None, Some("u1")),
        &id_expect(Some("u1")),
        &id_before(),
        &none(),
    );
    assert!(matches!(v, Verdict::Match { .. }), "{v:?}");
}

#[test]
fn two_different_widget_ids_fail() {
    let v = run(
        &id_read(Some("u2"), None),
        &id_expect(Some("u1")),
        &id_before(),
        &none(),
    );
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

#[test]
fn a_selection_that_names_another_id_fails() {
    let v = run(
        &id_read(None, Some("u2")),
        &id_expect(Some("u1")),
        &id_before(),
        &none(),
    );
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

#[test]
fn stacks_compare_every_element_id() {
    let b = spec(vec![
        vec![app("a1"), stack("s1", &["e1", "e2"], None)],
        vec![app("a2")],
    ]);
    let e = spec(vec![
        vec![stack("s1", &["e1", "e2"], None)],
        vec![app("a2"), app("a1")],
    ]);
    let ok = spec(vec![
        vec![stack("s1", &["e1", "e2"], None)],
        vec![app("a2"), app("a1")],
    ]);
    assert!(run(&ok, &e, &b, &none()).holds_target());

    let bad = spec(vec![
        vec![stack("s1", &["e1", "e3"], None)],
        vec![app("a2"), app("a1")],
    ]);
    assert_eq!(mismatches(&run(&bad, &e, &b, &none()))[0].at, Site::Page(0));

    let fewer = spec(vec![
        vec![stack("s1", &["e1"], None)],
        vec![app("a2"), app("a1")],
    ]);
    assert_eq!(
        mismatches(&run(&fewer, &e, &b, &none()))[0].at,
        Site::Page(0)
    );
}

#[test]
fn a_stack_selection_is_not_compared_but_is_unverified() {
    let b = spec(vec![
        vec![app("a1"), stack("s1", &["e1", "e2"], Some("e2"))],
        vec![app("a2")],
    ]);
    let e = spec(vec![
        vec![stack("s1", &["e1", "e2"], Some("e2"))],
        vec![app("a2"), app("a1")],
    ]);
    // The phone dropped the selection (P14).
    let r = spec(vec![
        vec![stack("s1", &["e1", "e2"], None)],
        vec![app("a2"), app("a1")],
    ]);
    assert_eq!(
        matched(&run(&r, &e, &b, &none())),
        (
            vec![Tolerance::StackSelectionReset(vec![did("stack.s1")])],
            vec![Unverifiable::HiddenPages, Unverifiable::StackSelection]
        )
    );
}

// ---- G8: stray web clip -------------------------------------------------------------------

fn clip_before() -> Spec {
    spec(vec![apps(&["a1", "a2", "a3", "a4"])])
}

fn clip_expect() -> Spec {
    spec(vec![apps(&["a1", "a2", "a3"]), apps(&["a4"])])
}

fn clip_read(f: impl FnOnce(&mut Spec)) -> Spec {
    let mut r = clip_expect();
    f(&mut r);
    r
}

#[test]
fn g8_a_unique_stray_clip_on_an_existing_page_is_tolerated() {
    let r = clip_read(|r| r.pages[0].push(clip("c9")));
    let v = run(&r, &clip_expect(), &clip_before(), &none());
    assert_eq!(
        matched(&v),
        (
            vec![Tolerance::WebClipsAdded(vec![did("clip.c9")])],
            vec![Unverifiable::HiddenPages]
        )
    );
}

#[test]
fn g8_two_distinct_stray_clips_are_both_tolerated() {
    let r = clip_read(|r| {
        r.pages[0].push(clip("c8"));
        r.pages[1].insert(0, clip("c9"));
    });
    let v = run(&r, &clip_expect(), &clip_before(), &none());
    assert_eq!(
        tolerated(&v),
        &[Tolerance::WebClipsAdded(vec![
            did("clip.c8"),
            did("clip.c9")
        ])]
    );
}

#[test]
fn g8_fails_when_the_clip_was_in_before() {
    // P10: the plan dropped a clip, and it came back.
    let mut b = clip_before();
    b.pages[0].push(clip("c9"));
    let r = clip_read(|r| r.pages[0].push(clip("c9")));
    let v = run(&r, &clip_expect(), &b, &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
    assert_eq!(hints(&v), vec![PitfallHint::WebItemReturned]);
}

#[test]
fn g8_fails_when_the_clip_is_in_the_target() {
    // The target has the clip on page 1. The read has it on page 0: moved, not stray.
    let mut b = clip_before();
    b.pages[0].push(clip("c9"));
    let mut e = clip_expect();
    e.pages[1].push(clip("c9"));
    let r = clip_read(|r| r.pages[0].push(clip("c9")));
    let v = run(&r, &e, &b, &none());
    let at: Vec<Site> = mismatches(&v).iter().map(|m| m.at).collect();
    assert_eq!(at, vec![Site::Page(0), Site::Page(1)]);
}

#[test]
fn g8_fails_in_the_dock() {
    let mut r = clip_read(|_| {});
    r.dock.push(clip("c9"));
    let v = run(&r, &clip_expect(), &clip_before(), &none());
    assert_eq!(mismatches(&v)[0].at, Site::Dock);
}

#[test]
fn g8_fails_in_a_folder() {
    let mut e = clip_expect();
    e.pages[1].push(folder("F", &[&["f1", "f2"]]));
    let mut b = clip_before();
    b.pages[0].push(folder("F", &[&["f1", "f2"]]));
    let mut r = e.clone();
    r.pages[1][1] = folder("F", &[&["f1", "f2", "clip:c9"]]);
    let v = run(&r, &e, &b, &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(1));
}

#[test]
fn g8_fails_on_a_page_the_target_does_not_have() {
    let r = clip_read(|r| r.pages.push(vec![clip("c9")]));
    let v = run(&r, &clip_expect(), &clip_before(), &none());
    let m = mismatches(&v);
    assert_eq!(
        m[0].at,
        Site::PageCount {
            expected: 2,
            actual: 3
        }
    );
}

#[test]
fn g8_fails_when_the_page_count_changes_with_the_clip() {
    // The clip is on page 0, and a page vanished: the count differs.
    let r = spec(vec![vec![app("a1"), app("a2"), app("a3"), clip("c9")]]);
    let v = run(&r, &clip_expect(), &clip_before(), &none());
    assert!(matches!(
        mismatches(&v)[0].at,
        Site::PageCount {
            expected: 2,
            actual: 1
        }
    ));
}

#[test]
fn g8_fails_when_the_clip_is_not_unique() {
    // Two clips with one display id read as anonymous items: no id to tolerate.
    let r = clip_read(|r| {
        r.pages[0].push(clip("c9"));
        r.pages[1].push(clip("c9"));
    });
    let v = run(&r, &clip_expect(), &clip_before(), &none());
    assert_eq!(mismatches(&v).len(), 2);
}

#[test]
fn g8_does_not_cover_web_apps_or_other_items() {
    let r = clip_read(|r| r.pages[0].push(web_app("w9")));
    let v = run(&r, &clip_expect(), &clip_before(), &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

// ---- C7: an app installed during the write ------------------------------------------------

fn installed(read: &Spec, f: &WriteFacts, p: ReadbackPolicy) -> Verdict {
    run_with(read, &clip_expect(), &clip_before(), f, p)
}

fn with_extra(it: It) -> Spec {
    clip_read(|r| r.pages[0].push(it))
}

#[test]
fn c7_an_app_unknown_to_the_inventory_is_tolerated() {
    let f = facts(&["lib1"], &["a1", "a2", "a3", "a4", "lib1"]);
    let v = installed(&with_extra(app("new1")), &f, ReadbackPolicy::default());
    assert_eq!(
        matched(&v),
        (
            vec![Tolerance::AppInstalledDuringWrite(vec![bid("new1")])],
            vec![Unverifiable::HiddenPages]
        )
    );
}

#[test]
fn c7_an_app_in_ignored_always_fails() {
    // The P1/P2 signature: an app the write put in `ignored` is on a page.
    let f = facts(&["new1"], &[]);
    let v = installed(&with_extra(app("new1")), &f, ReadbackPolicy::default());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
    assert_eq!(hints(&v), vec![PitfallHint::LibraryAppsAppended]);
}

#[test]
fn c7_an_app_in_ignored_fails_in_every_mode() {
    let f = facts(&["new1"], &[]);
    for added_apps in [AddedApps::Never, AddedApps::InstalledDuringWrite] {
        let p = ReadbackPolicy { added_apps };
        assert!(matches!(
            installed(&with_extra(app("new1")), &f, p),
            Verdict::Mismatch(_)
        ));
    }
}

#[test]
fn c7_an_app_known_to_the_inventory_but_not_ignored_fails() {
    // For example a hidden app the flag left out of `ignored`. It was installed before the write.
    let f = facts(&[], &["new1"]);
    let v = installed(&with_extra(app("new1")), &f, ReadbackPolicy::default());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

#[test]
fn c7_strict_mode_tolerates_no_added_app() {
    let v = installed(&with_extra(app("new1")), &none(), ReadbackPolicy::strict());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

#[test]
fn c7_an_app_that_was_in_before_is_not_new() {
    // `a9` was on screen before, and the target drops it. It is back, so it is not new.
    let mut b = clip_before();
    b.pages[0].push(app("a9"));
    let r = with_extra(app("a9"));
    let v = run(&r, &clip_expect(), &b, &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

#[test]
fn c7_an_app_in_the_target_is_not_new() {
    // `a4` is in the target on page 1. A copy on page 0 is a second copy: ids repeat, so both
    // read as anonymous items and nothing matches.
    let v = installed(&with_extra(app("a4")), &none(), ReadbackPolicy::default());
    assert!(matches!(v, Verdict::Mismatch(_)));
}

#[test]
fn c7_an_added_app_in_the_dock_fails() {
    let mut r = clip_expect();
    r.dock.push(app("new1"));
    let v = installed(&r, &none(), ReadbackPolicy::default());
    assert_eq!(mismatches(&v)[0].at, Site::Dock);
}

#[test]
fn c7_an_added_app_in_a_folder_fails() {
    let mut e = clip_expect();
    e.pages[1].push(folder("F", &[&["f1", "f2"]]));
    let mut b = clip_before();
    b.pages[0].push(folder("F", &[&["f1", "f2"]]));
    let mut r = e.clone();
    r.pages[1][1] = folder("F", &[&["f1", "f2", "new1"]]);
    let v = run(&r, &e, &b, &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(1));
}

#[test]
fn c7_an_added_app_on_a_new_page_fails() {
    let r = clip_read(|r| r.pages.push(vec![app("new1")]));
    let v = installed(&r, &none(), ReadbackPolicy::default());
    assert!(matches!(
        mismatches(&v)[0].at,
        Site::PageCount {
            expected: 2,
            actual: 3
        }
    ));
}

#[test]
fn g6_an_added_offloaded_icon_is_never_tolerated() {
    // The inventory cannot confirm an offloaded icon, so it never counts as installed during
    // the write.
    let v = installed(&with_extra(off("new1")), &none(), ReadbackPolicy::default());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

#[test]
fn g6_an_offloaded_icon_in_ignored_is_the_library_signature() {
    let mut r = clip_expect();
    r.pages[0].push(off("new1"));
    r.pages[1].push(app("z"));
    // Not trailing on the last page: the hint comes from `ignored` alone.
    let mut e = clip_expect();
    e.pages[1].push(app("z"));
    let mut b = clip_before();
    b.pages[0].push(app("z"));
    let f = facts(&["new1"], &[]);
    let v = run(&r, &e, &b, &f);
    assert_eq!(hints(&v), vec![PitfallHint::LibraryAppsAppended]);
}

// ---- strict structure ---------------------------------------------------------------------

#[test]
fn the_dock_must_match_exactly() {
    let mut r = expect();
    r.dock.swap(0, 1);
    let v = run(&r, &expect(), &before(), &none());
    assert_eq!(mismatches(&v).len(), 1);
    assert_eq!(mismatches(&v)[0].at, Site::Dock);
}

#[test]
fn order_must_match_exactly() {
    let mut r = expect();
    r.pages[0].swap(0, 2);
    let v = run(&r, &expect(), &before(), &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
    assert_eq!(mismatches(&v)[0].hint, None);
}

#[test]
fn a_moved_item_fails_on_both_pages() {
    let r = before_after_wrong_move();
    let v = run(&r, &expect(), &before(), &none());
    let at: Vec<Site> = mismatches(&v).iter().map(|m| m.at).collect();
    assert_eq!(at, vec![Site::Page(0), Site::Page(1)]);
}

fn before_after_wrong_move() -> Spec {
    // `a3` moved instead of `a4`.
    spec(vec![apps(&["a1", "a2", "a4"]), {
        let mut p = apps(&["b1", "b2"]);
        p.push(folder("F", &[&["f1", "f2"]]));
        p.push(app("a3"));
        p
    }])
}

#[test]
fn a_folder_with_another_name_or_members_fails() {
    let mut r = expect();
    r.pages[1][2] = folder("G", &[&["f1", "f2"]]);
    assert!(matches!(
        run(&r, &expect(), &before(), &none()),
        Verdict::Mismatch(_)
    ));
    let mut r = expect();
    r.pages[1][2] = folder("F", &[&["f1"], &["f2"]]);
    assert!(matches!(
        run(&r, &expect(), &before(), &none()),
        Verdict::Mismatch(_)
    ));
}

#[test]
fn empty_pages_do_not_count() {
    let mut r = expect();
    r.pages.insert(1, vec![]);
    r.pages.push(vec![]);
    assert_eq!(
        matched(&run(&r, &expect(), &before(), &none())).0,
        vec![Tolerance::EmptyPagesDropped(2)]
    );
}

#[test]
fn the_page_count_must_match() {
    let mut r = expect();
    r.pages.push(apps(&["z1"]));
    let v = run(&r, &expect(), &before(), &none());
    let m = mismatches(&v);
    assert_eq!(
        m[0].at,
        Site::PageCount {
            expected: 2,
            actual: 3
        }
    );
    assert_eq!(m[1].at, Site::Page(2));
    assert_eq!(m[1].expected, vec![]);
    assert_eq!(m[1].actual.len(), 1);
}

// ---- hints --------------------------------------------------------------------------------

#[test]
fn hint_pages_truncated() {
    let b = spec(vec![apps(&["a1", "a2"]), apps(&["b1"])]);
    let e = spec(vec![apps(&["a1"]), apps(&["a2"]), apps(&["b1"])]);
    let r = spec(vec![apps(&["a1"]), apps(&["a2"])]);
    let v = run(&r, &e, &b, &none());
    assert_eq!(hints(&v), vec![PitfallHint::PagesTruncated]);
}

#[test]
fn no_truncation_hint_when_the_pages_differ() {
    let b = spec(vec![apps(&["a1", "a2"]), apps(&["b1"])]);
    let e = spec(vec![apps(&["a1"]), apps(&["a2"]), apps(&["b1"])]);
    let r = spec(vec![apps(&["a2"]), apps(&["a1"])]);
    let v = run(&r, &e, &b, &none());
    assert!(!hints(&v).contains(&PitfallHint::PagesTruncated));
}

#[test]
fn hint_folder_vanished() {
    let b = spec(vec![apps(&["a1", "a2", "a3"])]);
    let e = spec(vec![vec![folder("F", &[&["a1", "a2"]]), app("a3")]]);
    let r = spec(vec![apps(&["a3"])]);
    let v = run(&r, &e, &b, &none());
    assert_eq!(hints(&v), vec![PitfallHint::FolderVanished]);
}

#[test]
fn no_folder_hint_when_the_folder_is_there_but_wrong() {
    let b = spec(vec![apps(&["a1", "a2", "a3"])]);
    let e = spec(vec![vec![folder("F", &[&["a1", "a2"]]), app("a3")]]);
    let r = spec(vec![vec![folder("F", &[&["a1"]]), app("a3"), app("a2")]]);
    let v = run(&r, &e, &b, &none());
    assert!(!hints(&v).contains(&PitfallHint::FolderVanished));
}

#[test]
fn hint_helper_dropped() {
    let b = spec(vec![apps(&["a1", "a2", "a3"])]);
    let e = spec(vec![apps(&["a1", "a2", "h1"])]);
    let r = spec(vec![apps(&["a1", "a2"])]);
    let v = run(&r, &e, &b, &none());
    assert_eq!(hints(&v), vec![PitfallHint::HelperDropped]);
}

#[test]
fn no_helper_hint_for_an_app_that_is_elsewhere() {
    let b = spec(vec![apps(&["a1", "a2", "a3"])]);
    let e = spec(vec![apps(&["a1", "a2", "a3"]), apps(&["h1"])]);
    let r = spec(vec![apps(&["a1", "a2"]), apps(&["h1", "a3"])]);
    let v = run(&r, &e, &b, &none());
    assert!(!hints(&v).contains(&PitfallHint::HelperDropped));
}

#[test]
fn hint_library_apps_appended_by_trailing_position() {
    // An unlisted app at the end of the last page, with no inventory facts at all.
    let r = clip_read(|r| r.pages[1].push(app("new1")));
    let v = installed(&r, &none(), ReadbackPolicy::strict());
    assert_eq!(hints(&v), vec![PitfallHint::LibraryAppsAppended]);
}

#[test]
fn hint_gaps_closed_on_a_pinned_page() {
    use tidy_core::{Cell, ItemId};
    let b = spec(vec![apps(&["a1", "a2", "a3", "a4"])]);
    let e_spec = spec(vec![apps(&["a1", "a2", "a3"]), apps(&["a4"])]);
    let a1 = ItemId::Display(did("com.example.a1"));
    let mut e = Judge::new(&e_spec.reply());
    e.session.pin(&a1, Cell::new(5).unwrap()).unwrap();

    // Screen order on the target: a2 and a3 take cells 0 and 1, a1 sits at cell 5.
    let right = spec(vec![apps(&["a2", "a3", "a1"]), apps(&["a4"])]);
    let v = e.judge(
        &right.reply(),
        &b.reply(),
        &none(),
        &ReadbackPolicy::default(),
    );
    assert_eq!(
        matched(&v),
        (vec![], vec![Unverifiable::Pins, Unverifiable::HiddenPages])
    );

    // Gaps closed: the phone lists a1 first.
    let closed = spec(vec![apps(&["a1", "a2", "a3"]), apps(&["a4"])]);
    let v = e.judge(
        &closed.reply(),
        &b.reply(),
        &none(),
        &ReadbackPolicy::default(),
    );
    assert_eq!(hints(&v), vec![PitfallHint::GapsClosedOnPinnedPage]);
}

#[test]
fn no_gap_hint_on_an_unpinned_page() {
    let mut r = expect();
    r.pages[0].swap(0, 1);
    let v = run(&r, &expect(), &before(), &none());
    assert_eq!(hints(&v), vec![]);
}

// ---- canon and fingerprint over decoded layouts -------------------------------------------

#[test]
fn canon_ignores_everything_a_write_changes() {
    // Dates and extra keys differ; the canonical forms match.
    let a = expect().layout();
    let b = expect().layout();
    assert_eq!(canon(&a), canon(&b));
    assert_eq!(fingerprint(&canon(&a)), fingerprint(&canon(&b)));
    assert_ne!(
        fingerprint(&canon(&a)),
        fingerprint(&canon(&before().layout()))
    );
}

// ---- review fixes: what canonical equality must not hide ----------------------------------

fn id_spec(w: It) -> Spec {
    spec(vec![vec![app("a1"), w], vec![app("p1"), app("a2")]])
}

#[test]
fn two_different_selections_without_unique_ids_fail() {
    // RJ: with no `uniqueIdentifier`, the selection is the id. `u1` and `u2` are two widgets.
    let e = id_spec(widget_with("w1", "small", None, Some("u1")));
    let r = id_spec(widget_with("w1", "small", None, Some("u2")));
    assert_ne!(canon(&r.layout()), canon(&e.layout()));
    let v = run(&r, &e, &id_before(), &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

#[test]
fn a_single_widget_is_not_an_empty_stack() {
    let single = widget("w1", "small");
    let Value::Dictionary(mut d) = value(&single) else {
        unreachable!()
    };
    d.insert("elements".to_owned(), Value::Array(vec![]));
    let empty_stack = raw(Value::Dictionary(d));
    let (s, st) = (id_spec(single), id_spec(empty_stack));
    assert_ne!(canon(&s.layout()), canon(&st.layout()));
    assert_eq!(
        mismatches(&run(&st, &s, &id_before(), &none()))[0].at,
        Site::Page(0)
    );
    assert_eq!(
        mismatches(&run(&s, &st, &id_before(), &none()))[0].at,
        Site::Page(0)
    );
}

#[test]
fn g8_fails_when_one_copy_of_a_duplicated_clip_returns() {
    // `before` held two copies of `c9`, so both read as anonymous items. The target dropped both.
    // One copy back is P10, not a new clip.
    let mut b = clip_before();
    b.pages[0].push(clip("c9"));
    b.pages[0].push(clip("c9"));
    let r = clip_read(|r| r.pages[0].push(clip("c9")));
    let v = run(&r, &clip_expect(), &b, &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
    assert_eq!(hints(&v), vec![PitfallHint::WebItemReturned]);
}

#[test]
fn c7_fails_when_one_copy_of_a_duplicated_app_returns() {
    let mut b = clip_before();
    b.pages[0].push(app("n1"));
    b.pages[0].push(app("n1"));
    let r = clip_read(|r| r.pages[0].push(app("n1")));
    let v = run(&r, &clip_expect(), &b, &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
}

fn folder_of(children: Vec<Value>) -> It {
    raw(dict(vec![
        ("displayName", s("F")),
        ("listType", s("folder")),
        ("iconLists", Value::Array(vec![Value::Array(children)])),
    ]))
}

fn app_v(n: &str) -> Value {
    value(&app(n))
}

#[test]
fn an_entry_decode_drops_is_still_compared() {
    let junk = || Value::String("junk".to_owned());
    // An extra bare string in a folder.
    let mut r = expect();
    r.pages[1][2] = folder_of(vec![app_v("f1"), app_v("f2"), junk()]);
    let v = run(&r, &expect(), &before(), &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(1));
    // On a page.
    let mut r = expect();
    r.pages[0].push(raw(junk()));
    let v = run(&r, &expect(), &before(), &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(0));
    // In the dock.
    let mut r = expect();
    r.dock.push(raw(junk()));
    let v = run(&r, &expect(), &before(), &none());
    assert_eq!(mismatches(&v)[0].at, Site::Dock);
    // An empty folder page.
    let mut r = expect();
    r.pages[1][2] = raw(dict(vec![
        ("displayName", s("F")),
        ("listType", s("folder")),
        (
            "iconLists",
            Value::Array(vec![
                Value::Array(vec![app_v("f1"), app_v("f2")]),
                Value::Array(vec![]),
            ]),
        ),
    ]));
    let v = run(&r, &expect(), &before(), &none());
    assert_eq!(mismatches(&v)[0].at, Site::Page(1));
}

#[test]
fn a_dropped_entry_the_target_also_has_matches() {
    // A locked page goes out as the phone sent it, so a read of it holds the same entries.
    let with_junk = |mut sp: Spec| {
        sp.pages[1][2] = folder_of(vec![app_v("f1"), app_v("f2"), Value::String("junk".into())]);
        sp.pages[0].push(raw(Value::String("x".into())));
        sp
    };
    let v = run(
        &with_junk(expect()),
        &with_junk(expect()),
        &with_junk(before()),
        &none(),
    );
    assert!(v.holds_target(), "{v:?}");
}

fn predictions(size: &str) -> It {
    raw(dict(vec![
        ("elementType", s("appPredictions")),
        ("displayIdentifier", s("opaque.p")),
        ("gridSize", s(size)),
    ]))
}

#[test]
fn an_opaque_tile_that_changes_size_fails() {
    let b = spec(vec![
        vec![predictions("small"), app("a1"), app("a2")],
        vec![app("p1")],
    ]);
    let e = spec(vec![
        vec![predictions("small"), app("a1")],
        vec![app("p1"), app("a2")],
    ]);
    let r = spec(vec![
        vec![predictions("medium"), app("a1")],
        vec![app("p1"), app("a2")],
    ]);
    assert_ne!(canon(&r.layout()), canon(&e.layout()));
    assert_eq!(mismatches(&run(&r, &e, &b, &none()))[0].at, Site::Page(0));
    assert!(run(&e, &e, &b, &none()).holds_target());
}

fn unnamed(millis: u64) -> It {
    let at = SystemTime::UNIX_EPOCH + Duration::from_millis(millis);
    raw(dict(vec![
        ("displayName", s("Unnamed")),
        ("iconModDate", Value::Date(at.into())),
    ]))
}

#[test]
fn dates_do_not_change_an_anonymous_item() {
    let b = spec(vec![
        vec![unnamed(1_700_000_000_250), app("a1"), app("a2")],
        vec![app("p1")],
    ]);
    let e = spec(vec![
        vec![unnamed(1_700_000_000_250), app("a1")],
        vec![app("p1"), app("a2")],
    ]);
    // The phone kept the date to whole seconds, or set a new one.
    for millis in [1_700_000_000_000, 1_800_000_000_000] {
        let r = spec(vec![
            vec![unnamed(millis), app("a1")],
            vec![app("p1"), app("a2")],
        ]);
        assert_eq!(
            fingerprint(&canon(&r.layout())),
            fingerprint(&canon(&e.layout()))
        );
        assert!(run(&r, &e, &b, &none()).holds_target());
    }
}

// ---- review fixes: a match keeps every draft key -------------------------------------------

/// `Session::compare_readback` of `read` against the draft, once the phone answered with it.
/// `before` is the base's spec.
fn readback(session: &mut Session, looks: &Looks, before: &Spec, read: &Spec) -> Verdict {
    looks.saw(&read.reply());
    session
        .compare_readback(
            &read.reply(),
            Arc::new(Grid::default()),
            &before.reply(),
            &none(),
            &ReadbackPolicy::default(),
        )
        .unwrap()
}

#[test]
fn a_tolerated_match_keeps_every_draft_page_key() {
    let grid = Arc::new(Grid::default());
    let b = spec(vec![apps(&["a1", "a2", "a3"])]);
    let looks = Looks::new();
    let (mut session, _) = Session::read(&b.reply(), grid.clone(), &looks).unwrap();
    let a3 = ItemId::Display(did("com.example.a3"));
    session.move_to_new_page(&a3, 1).unwrap();
    let draft: Vec<PageKey> = session.layout().pages().iter().map(|p| p.key()).collect();

    // The new page came back with two stray clips: a match, with a tolerance.
    let r = spec(vec![
        apps(&["a1", "a2"]),
        vec![app("a3"), clip("c8"), clip("c9")],
    ]);
    let v = readback(&mut session, &looks, &b, &r);
    assert_eq!(
        tolerated(&v),
        &[Tolerance::WebClipsAdded(vec![
            did("clip.c8"),
            did("clip.c9")
        ])]
    );
    session
        .readback_after_apply(&r.reply(), grid, v.held().unwrap())
        .unwrap();
    let read: Vec<PageKey> = session.layout().pages().iter().map(|p| p.key()).collect();
    assert_eq!(read, draft);
}

#[test]
fn a_tolerated_match_keeps_every_draft_folder_key() {
    let grid = Arc::new(Grid::default());
    let b = spec(vec![apps(&["a1", "a2", "a3"]), apps(&["p1"])]);
    let looks = Looks::new();
    let (mut session, _) = Session::read(&b.reply(), grid.clone(), &looks).unwrap();
    let id = |n: &str| ItemId::Display(did(&format!("com.example.{n}")));
    session.create_folder(&id("a1"), &id("a2"), "F").unwrap();
    session.move_to_new_page(&id("a3"), 2).unwrap();
    let folder_key = |s: &Session| match &s.layout().pages()[0].tiles()[0] {
        tidy_core::Tile::Folder(f) => f.key(),
        other => panic!("{other:?}"),
    };
    let draft_folder = folder_key(&session);
    let draft: Vec<PageKey> = session.layout().pages().iter().map(|p| p.key()).collect();

    let r = spec(vec![
        vec![folder("F", &[&["a2", "a1"]]), clip("c9")],
        apps(&["p1"]),
        apps(&["a3"]),
    ]);
    let v = readback(&mut session, &looks, &b, &r);
    assert!(v.holds_target(), "{v:?}");
    session
        .readback_after_apply(&r.reply(), grid, v.held().unwrap())
        .unwrap();
    assert_eq!(folder_key(&session), draft_folder);
    let read: Vec<PageKey> = session.layout().pages().iter().map(|p| p.key()).collect();
    assert_eq!(read, draft);
}

#[test]
fn a_proof_works_only_for_its_read_and_its_draft() {
    let grid = Arc::new(Grid::default());
    let b = spec(vec![apps(&["a1", "a2", "a3"])]);
    let looks = Looks::new();
    let (mut session, _) = Session::read(&b.reply(), grid.clone(), &looks).unwrap();
    let a3 = ItemId::Display(did("com.example.a3"));
    session.move_to_new_page(&a3, 1).unwrap();
    let r = spec(vec![apps(&["a1", "a2"]), vec![app("a3"), clip("c9")]]);
    let v = readback(&mut session, &looks, &b, &r);
    let held = v.held().unwrap();

    // Another reply.
    let other = spec(vec![apps(&["a1", "a2"]), vec![app("a3"), clip("c8")]]);
    let draft = session.layout().clone();
    assert_eq!(
        session.readback_after_apply(&other.reply(), grid.clone(), held),
        Err(DecodeError::NotVerified)
    );
    assert_eq!(session.layout(), &draft);

    // Another draft.
    assert!(session.undo());
    let undone = session.layout().clone();
    assert_eq!(
        session.readback_after_apply(&r.reply(), grid, held),
        Err(DecodeError::NotVerified)
    );
    assert_eq!(session.layout(), &undone);
    assert!(session.can_redo());
}

// ---- review round 4 --------------------------------------------------------------------------

#[test]
fn a_moved_widget_is_never_a_match_even_with_other_tolerances() {
    // The read drops an empty page, holds a stray clip, and swaps two widgets. Each transform
    // alone has an exact precondition, but where SpringBoard puts a widget is inferred, not
    // measured: a moved widget is no evidence that the write landed.
    let b = spec(vec![
        vec![app("a1"), widget("w1", "small"), widget("w2", "small")],
        vec![app("p1")],
    ]);
    let e = spec(vec![vec![
        widget("w1", "small"),
        widget("w2", "small"),
        app("a1"),
    ]]);
    let r = spec(vec![
        vec![],
        vec![
            clip("c9"),
            widget("w2", "small"),
            widget("w1", "small"),
            app("a1"),
        ],
    ]);
    let v = run(&r, &e, &b, &none());
    assert!(
        matches!(
            v,
            Verdict::Inconclusive {
                reason: Unproven::WidgetsMoved,
                ..
            }
        ),
        "{v:?}"
    );
}

fn ignored_lookalike(url: Value) -> It {
    raw(dict(vec![
        ("bundleIdentifier", s("com.example.lib1")),
        ("displayIdentifier", s("com.example.lib1")),
        ("webClipURL", url),
    ]))
}

#[test]
fn an_extra_entry_with_an_ignored_id_is_never_a_stray() {
    let f = facts(&["lib1"], &[]);
    for url in [Value::Boolean(false), s("https://example.test/")] {
        for p in [ReadbackPolicy::strict(), ReadbackPolicy::default()] {
            let v = installed(&with_extra(ignored_lookalike(url.clone())), &f, p);
            assert!(matches!(v, Verdict::Mismatch(_)), "{v:?}");
        }
    }
}

#[test]
fn a_web_clip_needs_a_url_string_and_the_web_clip_shape() {
    let lookalikes = [
        dict(vec![
            ("displayIdentifier", s("clip.c9")),
            ("webClipURL", Value::Boolean(false)),
        ]),
        dict(vec![
            ("displayIdentifier", s("clip.c9")),
            ("webClipURL", s("")),
        ]),
        dict(vec![
            ("displayIdentifier", s("clip.c9")),
            ("webClipURL", Value::Array(vec![s("https://example.test/")])),
        ]),
        // A web clip has no bundle id.
        dict(vec![
            ("bundleIdentifier", s("com.example.c9")),
            ("displayIdentifier", s("clip.c9")),
            ("webClipURL", s("https://example.test/")),
        ]),
    ];
    for l in lookalikes {
        let r = clip_read(|r| r.pages[0].push(raw(l.clone())));
        let v = run_with(
            &r,
            &clip_expect(),
            &clip_before(),
            &none(),
            ReadbackPolicy::strict(),
        );
        assert!(matches!(v, Verdict::Mismatch(_)), "{l:?} gave {v:?}");
    }
}

fn dated_app(n: &str, extra: Vec<(&str, Value)>) -> It {
    let id = format!("com.example.{n}");
    let mut p = vec![("bundleIdentifier", s(&id)), ("displayIdentifier", s(&id))];
    p.extend(extra);
    raw(dict(p))
}

fn at(millis: u64) -> Value {
    Value::Date((SystemTime::UNIX_EPOCH + Duration::from_millis(millis)).into())
}

#[test]
fn only_icon_mod_date_is_volatile() {
    let b = spec(vec![vec![app("a1"), app("a2")], vec![app("p1")]]);
    let e = |x: It| spec(vec![vec![x], vec![app("p1"), app("a2")]]);
    let base = || dated_app("a1", vec![("installDate", at(1_700_000_000_250))]);
    let target = e(base());

    // A date-valued field that a decode would see, added or changed: not a match.
    let added_type = dated_app(
        "a1",
        vec![
            ("installDate", at(1_700_000_000_250)),
            ("elementType", at(1)),
        ],
    );
    let changed = dated_app("a1", vec![("installDate", at(1_700_000_000_000))]);
    let dropped = dated_app("a1", vec![]);
    let retyped = dated_app("a1", vec![("installDate", s("2023-11-14"))]);
    for x in [added_type, changed, dropped, retyped] {
        let v = run(&e(x.clone()), &target, &b, &none());
        assert!(!v.holds_target(), "{:?} gave {v:?}", value(&x));
    }

    // `iconModDate`, of any type, never counts.
    for mod_date in [at(1_800_000_000_000), s("now"), Value::from(5)] {
        let x = dated_app(
            "a1",
            vec![
                ("installDate", at(1_700_000_000_250)),
                ("iconModDate", mod_date),
            ],
        );
        assert!(run(&e(x), &target, &b, &none()).holds_target());
    }
}

#[test]
fn a_readback_on_another_grid_is_a_mismatch() {
    let grid = Arc::new(Grid::default());
    let b = spec(vec![apps(&["a1", "a2", "a3"])]);
    let looks = Looks::new();
    let (mut session, _) = Session::read(&b.reply(), grid.clone(), &looks).unwrap();
    let a3 = ItemId::Display(did("com.example.a3"));
    session.move_to_new_page(&a3, 1).unwrap();
    let r = spec(vec![apps(&["a1", "a2"]), apps(&["a3"])]);
    let wide = Arc::new(Grid {
        cols: 5,
        ..Grid::default()
    });
    looks.saw(&r.reply());
    let v = session
        .compare_readback(
            &r.reply(),
            wide,
            &b.reply(),
            &none(),
            &ReadbackPolicy::default(),
        )
        .unwrap();
    assert!(matches!(v, Verdict::Mismatch(_)), "{v:?}");
    assert!(v.held().is_none());
    assert!(readback(&mut session, &looks, &b, &r).holds_target());
}

#[test]
fn a_degenerate_grid_is_rejected() {
    let b = spec(vec![apps(&["a1", "a2", "a3"])]);
    let degenerate = [
        Grid {
            cols: 0,
            ..Grid::default()
        },
        Grid {
            rows: 0,
            ..Grid::default()
        },
        Grid {
            dock_slots: 0,
            ..Grid::default()
        },
        Grid {
            folder_page_slots: 0,
            ..Grid::default()
        },
    ];
    let looks = Looks::new();
    let (mut session, _) = Session::read(&b.reply(), Arc::new(Grid::default()), &looks).unwrap();
    for g in degenerate {
        let g = Arc::new(g);
        assert!(
            Session::read(&b.reply(), g.clone(), &tidy_core::Looks::new()).is_err(),
            "{g:?}"
        );
        assert!(session.reread(&b.reply(), g.clone()).is_err(), "{g:?}");
        // A readback on it is a mismatch, and reporting it does not panic.
        looks.saw(&b.reply());
        let v = session
            .compare_readback(
                &b.reply(),
                g,
                &b.reply(),
                &none(),
                &ReadbackPolicy::default(),
            )
            .unwrap();
        assert!(!v.holds_target(), "{v:?}");
    }
}

// ---- review round 5: a removed stray moves the widgets after it -----------------------------

/// `before` holds the target's items in another order, so a read of the target is not `before`.
fn cell_before(target_page: Vec<It>) -> Spec {
    let mut p = target_page;
    p.reverse();
    spec(vec![p, vec![app("p1")]])
}

fn moved_by_a_stray(read_page: Vec<It>, target_page: Vec<It>, f: &WriteFacts) -> Verdict {
    let e = spec(vec![target_page.clone()]);
    run(&spec(vec![read_page]), &e, &cell_before(target_page), f)
}

fn assert_widgets_moved(v: &Verdict, page: usize, ids: &[&str]) {
    let Verdict::Inconclusive {
        tolerated,
        reason: Unproven::WidgetsMoved,
    } = v
    else {
        panic!("expected widgets moved, got {v:?}");
    };
    let want = Tolerance::WidgetsReflowed {
        page,
        ids: ids.iter().map(|d| did(d)).collect(),
    };
    assert!(tolerated.contains(&want), "{v:?}");
}

#[test]
fn a_stray_clip_before_a_widget_moves_it_and_is_never_a_match() {
    // 4 x 6 grid. Target: the small widget at cell 0, `a1` at cell 2. Read: the fresh clip at
    // cell 0 pushes the widget to cell 1. Removing the clip makes the lists equal, but the
    // widget is not where the target puts it.
    let v = moved_by_a_stray(
        vec![clip("c9"), widget("w1", "small"), app("a1")],
        vec![widget("w1", "small"), app("a1")],
        &none(),
    );
    assert_widgets_moved(&v, 0, &["widget.w1"]);
    assert!(tolerated(&v).contains(&Tolerance::WebClipsAdded(vec![did("clip.c9")])));
}

/// Review round 6: a page of 24 icons fills the 4 x 6 grid. A fresh clip before them pushes
/// `a24` to the next page on the phone. Removing the clip makes the lists equal, but the read
/// page does not place, so the read is no proof.
#[test]
fn a_stray_that_overflows_a_page_of_icons_is_never_a_match() {
    let names: Vec<String> = (1..=24).map(|i| format!("a{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let e = spec(vec![apps(&names), apps(&["p1", "p2"])]);
    let b = spec(vec![apps(&names), apps(&["p2", "p1"])]);
    let mut r = e.clone();
    r.pages[0].insert(0, clip("c9"));
    assert_eq!(
        run(&r, &e, &b, &none()),
        Verdict::Inconclusive {
            tolerated: vec![
                Tolerance::WidgetsReflowed {
                    page: 0,
                    ids: Vec::new(),
                },
                Tolerance::WebClipsAdded(vec![did("clip.c9")]),
            ],
            reason: Unproven::WidgetsMoved,
        }
    );
    // The same clip on a page with room is a match.
    let mut r = e.clone();
    r.pages[1].push(clip("c9"));
    assert!(run(&r, &e, &b, &none()).holds_target());
}

#[test]
fn a_stray_app_before_a_widget_moves_it_and_is_never_a_match() {
    let v = moved_by_a_stray(
        vec![app("new1"), widget("w1", "small"), app("a1")],
        vec![widget("w1", "small"), app("a1")],
        &none(),
    );
    assert_widgets_moved(&v, 0, &["widget.w1"]);
    assert!(tolerated(&v).contains(&Tolerance::AppInstalledDuringWrite(vec![bid("new1")])));
}

#[test]
fn a_stray_before_a_stack_or_an_opaque_tile_moves_it() {
    // A medium stack needs a free row pair: after the clip it starts at row 1.
    let v = moved_by_a_stray(
        vec![clip("c9"), stack("s1", &["x", "y"], None), app("a1")],
        vec![stack("s1", &["x", "y"], None), app("a1")],
        &none(),
    );
    assert_widgets_moved(&v, 0, &["stack.s1"]);
    let tile = || {
        raw(dict(vec![
            ("elementType", s("appPredictions")),
            ("displayIdentifier", s("opaque.p1")),
            ("gridSize", s("small")),
        ]))
    };
    let v = moved_by_a_stray(
        vec![clip("c9"), tile(), app("a1")],
        vec![tile(), app("a1")],
        &none(),
    );
    assert_widgets_moved(&v, 0, &["opaque.p1"]);
}

#[test]
fn a_moved_widget_is_caught_with_a_filled_widget_id_too() {
    // The stray moves the widget, and the read fills the widget id (P12). Neither transform may
    // hide the move.
    let v = moved_by_a_stray(
        vec![
            clip("c9"),
            widget_with("w1", "small", Some("U1"), None),
            app("a1"),
        ],
        vec![widget("w1", "small"), app("a1")],
        &none(),
    );
    assert_widgets_moved(&v, 0, &["widget.w1"]);
}

#[test]
fn a_stray_that_leaves_every_widget_in_place_still_matches() {
    // Target: widget at 0 (cells 0, 1, 4, 5), `a1` at 2, `a2` at 3. Read: the clip lands at 2 and
    // the apps move to 3 and 6. The widget keeps cell 0, so the clip is tolerated.
    let v = moved_by_a_stray(
        vec![widget("w1", "small"), clip("c9"), app("a1"), app("a2")],
        vec![widget("w1", "small"), app("a1"), app("a2")],
        &none(),
    );
    let (t, _) = matched(&v);
    assert_eq!(t, vec![Tolerance::WebClipsAdded(vec![did("clip.c9")])]);
    // A stray on a page with no widget moves no widget.
    let v = run(
        &spec(vec![
            vec![widget("w1", "small"), app("a1")],
            vec![clip("c9"), app("a2")],
        ]),
        &spec(vec![
            vec![widget("w1", "small"), app("a1")],
            vec![app("a2")],
        ]),
        &spec(vec![vec![app("a1"), widget("w1", "small"), app("a2")]]),
        &none(),
    );
    assert_eq!(
        matched(&v).0,
        vec![Tolerance::WebClipsAdded(vec![did("clip.c9")])]
    );
}

#[test]
fn widget_cells_that_cannot_be_established_are_never_a_match() {
    // A bare string has no footprint in tidy's model, so the widget's cell on this page is
    // unknown. With a stray removed, the read is equal to the target only as lists.
    let bare = || raw(s("com.example.bare1"));
    let v = moved_by_a_stray(
        vec![bare(), clip("c9"), widget("w1", "small"), app("a1")],
        vec![bare(), widget("w1", "small"), app("a1")],
        &none(),
    );
    assert_widgets_moved(&v, 0, &["widget.w1"]);
}

/// Review round 3 (PR 14), finding 4: a success lists what no read can check about the target.
/// The plan and the journal intent take it from `Session::target_limits`, so it must be the
/// list a live `Match` carries.
#[test]
fn the_target_limits_are_what_a_match_lists() {
    let b = spec(vec![
        vec![app("a1"), stack("s1", &["e1", "e2"], Some("e2"))],
        vec![app("a2")],
    ]);
    let e = spec(vec![
        vec![stack("s1", &["e1", "e2"], Some("e2"))],
        vec![app("a2"), app("a1")],
    ]);
    for target in [&e, &before()] {
        let mut j = Judge::new(&target.reply());
        let limits = j.session.target_limits();
        let (_, unverified) = matched(&j.judge(
            &target.reply(),
            &b.reply(),
            &none(),
            &ReadbackPolicy::default(),
        ));
        assert_eq!(limits, unverified);
        assert!(limits.contains(&Unverifiable::HiddenPages));
    }
}
