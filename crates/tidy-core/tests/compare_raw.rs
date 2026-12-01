//! `compare` on raw trees (O§6): the reads that round 3 of review found matching a different
//! target, a read in the shapes a real phone sends, and the widget reflow at scale. Synthetic
//! ids only.
#![allow(clippy::many_single_char_names)]

mod common;

use std::sync::Arc;

use bytes::Bytes;
use plist::Value;
use tidy_core::{
    DisplayId, Grid, ItemId, Looks, RawReply, ReadbackPolicy, Session, Site, Tolerance, Unproven,
    Verdict, WriteFacts,
};

use common::judge::judge;
use common::xml::{It, Spec, app, apps, clip, dict, raw, s, widget_with};

fn did(s: &str) -> DisplayId {
    DisplayId::parse(s).unwrap()
}

fn run(read: &RawReply, expect: &RawReply, before: &RawReply) -> Verdict {
    judge(
        read,
        expect,
        before,
        &WriteFacts::default(),
        &ReadbackPolicy::default(),
    )
}

fn run_specs(read: &Spec, expect: &Spec, before: &Spec) -> Verdict {
    run(&read.reply(), &expect.reply(), &before.reply())
}

fn sites(v: &Verdict) -> Vec<Site> {
    match v {
        Verdict::Mismatch(m) => m.iter().map(|m| m.at).collect(),
        other => panic!("expected a mismatch, got {other:?}"),
    }
}

fn reply_of(v: &Value) -> RawReply {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).unwrap();
    RawReply::parse(Bytes::from(out)).unwrap()
}

/// `before` holds `moved` on page 0; the target and the read hold it at the end of page 1.
fn with_move(page0: Vec<It>, page1: Vec<It>, read1: Vec<It>) -> Verdict {
    let mut b0 = page0.clone();
    b0.push(app("moved"));
    let b = Spec::new(apps(&["d1"]), vec![b0, page1.clone()]);
    let mut e1 = page1;
    e1.push(app("moved"));
    let e = Spec::new(apps(&["d1"]), vec![page0.clone(), e1]);
    let mut r1 = read1;
    r1.push(app("moved"));
    let r = Spec::new(apps(&["d1"]), vec![page0, r1]);
    run_specs(&r, &e, &b)
}

// ---- round 3 -------------------------------------------------------------------------------

fn predictions(elements: Option<Value>) -> It {
    let mut p = vec![
        ("elementType", s("appPredictions")),
        ("displayIdentifier", s("opaque.p")),
        ("gridSize", s("small")),
    ];
    if let Some(e) = elements {
        p.push(("elements", e));
    }
    raw(dict(p))
}

fn clip_at(url: &str) -> It {
    raw(dict(vec![
        ("displayIdentifier", s("clip.c1")),
        ("webClipURL", s(url)),
    ]))
}

#[test]
fn r3_1_a_web_clip_url_beside_an_opaque_tile_counts() {
    let v = with_move(
        vec![app("a1")],
        vec![predictions(None), clip_at("https://example.test/a")],
        vec![predictions(None), clip_at("https://example.test/b")],
    );
    assert_eq!(sites(&v), [Site::Page(1)]);
}

#[test]
fn r3_2_an_id_inside_an_opaque_tile_is_not_new() {
    let inside = |key: &str, id: &str| Value::Array(vec![dict(vec![(key, s(id))])]);
    // A web clip whose id an opaque tile holds, added on another page.
    let opaque = predictions(Some(inside("displayIdentifier", "clip.zz")));
    let b = Spec::new(
        apps(&["d1"]),
        vec![vec![app("a1"), app("m")], vec![opaque.clone()]],
    );
    let e = Spec::new(
        apps(&["d1"]),
        vec![vec![app("a1")], vec![opaque.clone(), app("m")]],
    );
    let r = Spec::new(
        apps(&["d1"]),
        vec![vec![app("a1"), clip("zz")], vec![opaque, app("m")]],
    );
    assert_eq!(sites(&run_specs(&r, &e, &b)), [Site::Page(0)]);

    // An app whose bundle id an opaque tile holds, added on another page.
    let opaque = predictions(Some(inside("bundleIdentifier", "com.example.n9")));
    let b = Spec::new(
        apps(&["d1"]),
        vec![vec![app("a1"), app("m")], vec![opaque.clone()]],
    );
    let e = Spec::new(
        apps(&["d1"]),
        vec![vec![app("a1")], vec![opaque.clone(), app("m")]],
    );
    let r = Spec::new(
        apps(&["d1"]),
        vec![vec![app("a1"), app("n9")], vec![opaque, app("m")]],
    );
    assert_eq!(sites(&run_specs(&r, &e, &b)), [Site::Page(0)]);
}

#[test]
fn r3_3_widgets_with_one_display_id_are_never_a_guessed_match() {
    let w = |unique: Option<&str>| widget_with("w", "small", unique, None);
    // On separate pages: target `[a]`, `[missing]`; read `[missing]`, `[b]`.
    let r = Spec::new(
        apps(&["d1"]),
        vec![vec![w(None), app("a1")], vec![w(Some("b")), app("moved")]],
    );
    let b = Spec::new(
        apps(&["d1"]),
        vec![vec![w(Some("a")), app("a1"), app("moved")], vec![w(None)]],
    );
    let e = Spec::new(
        apps(&["d1"]),
        vec![vec![w(Some("a")), app("a1")], vec![w(None), app("moved")]],
    );
    let v = run_specs(&r, &e, &b);
    assert!(matches!(v, Verdict::Inconclusive { .. }), "{v:?}");

    // On one page: target `[a, a, missing]`, read `[missing, a, b]`.
    let v = with_move(
        vec![app("a1")],
        vec![w(Some("a")), w(Some("a")), w(None)],
        vec![w(None), w(Some("a")), w(Some("b"))],
    );
    assert!(matches!(v, Verdict::Inconclusive { .. }), "{v:?}");
}

#[test]
fn r3_4_a_folder_default_name_counts() {
    let folder = |name: &str| {
        raw(dict(vec![
            ("defaultDisplayName", s(name)),
            ("listType", s("folder")),
            (
                "iconLists",
                Value::Array(vec![Value::Array(vec![common::xml::value(&app("f1"))])]),
            ),
        ]))
    };
    let v = with_move(
        vec![app("a1")],
        vec![folder("Games")],
        vec![folder("Finance")],
    );
    assert_eq!(sites(&v), [Site::Page(1)]);
}

#[test]
fn r3_5_the_top_level_shape_counts() {
    let a = |n: &str| common::xml::value(&app(n));
    let list = |v: Vec<Value>| Value::Array(v);
    let legacy = |button_bar: Option<Value>, pages: Vec<Value>| {
        let mut p = vec![];
        if let Some(b) = button_bar {
            p.push(("buttonBar", b));
        }
        p.push(("iconLists", list(pages)));
        dict(p)
    };
    let before = reply_of(&legacy(
        Some(Value::Boolean(false)),
        vec![list(vec![a("x")])],
    ));

    // A missing `buttonBar` is not `buttonBar: false`.
    let e = reply_of(&legacy(
        Some(Value::Boolean(false)),
        vec![list(vec![a("a1")])],
    ));
    let r = reply_of(&legacy(None, vec![list(vec![a("a1")])]));
    assert_eq!(sites(&run(&r, &e, &before)), [Site::TopLevel]);

    // The list form is not the dictionary form of the same content.
    let e = reply_of(&list(vec![list(vec![a("d1")]), list(vec![a("a1")])]));
    let r = reply_of(&legacy(
        Some(list(vec![a("d1")])),
        vec![list(vec![a("a1")])],
    ));
    assert_eq!(sites(&run(&r, &e, &before)), [Site::TopLevel]);

    // A page moved across a malformed slot.
    let junk = s("junk");
    let e = reply_of(&list(vec![
        list(vec![a("d1")]),
        list(vec![a("a1")]),
        junk.clone(),
        list(vec![a("a2")]),
    ]));
    let r = reply_of(&list(vec![
        list(vec![a("d1")]),
        list(vec![a("a2")]),
        junk.clone(),
        list(vec![a("a1")]),
    ]));
    assert_eq!(sites(&run(&r, &e, &before)), [Site::TopLevel]);
    let r = reply_of(&list(vec![
        list(vec![a("d1")]),
        list(vec![a("a1")]),
        list(vec![a("a2")]),
        junk,
    ]));
    assert_eq!(sites(&run(&r, &e, &before)), [Site::TopLevel]);
}

/// A list-form reply with an empty dock and one page of small widgets. `display(i)` names
/// widget `i`, `unique(i)` gives its `uniqueIdentifier`.
fn widget_page(
    n: usize,
    reverse: bool,
    display: impl Fn(usize) -> String,
    unique: impl Fn(usize) -> Option<String>,
) -> RawReply {
    let mut page: Vec<Value> = (0..n)
        .map(|i| {
            let mut p = vec![
                ("elementType", s("widget")),
                ("displayIdentifier", s(&display(i))),
                ("gridSize", s("small")),
            ];
            if let Some(u) = unique(i) {
                p.push(("uniqueIdentifier", s(&u)));
            }
            dict(p)
        })
        .collect();
    if reverse {
        page.reverse();
    }
    reply_of(&Value::Array(vec![
        Value::Array(vec![]),
        Value::Array(page),
    ]))
}

#[test]
fn r3_6_widget_reflow_is_linear() {
    let b = reply_of(&Value::Array(vec![Value::Array(vec![])]));

    // Widgets with their own ids, read in reverse, every other one without its id. Every
    // widget pairs, but they moved: inconclusive, never a match.
    let n = 3000;
    let own = |i: usize| format!("widget.w{i}");
    let e = widget_page(n, false, own, |i| Some(format!("u{i}")));
    let r = widget_page(n, true, own, |i| {
        i.is_multiple_of(2).then(|| format!("u{i}"))
    });
    let v = run(&r, &e, &b);
    let Verdict::Inconclusive {
        tolerated,
        reason: Unproven::WidgetsMoved,
    } = &v
    else {
        panic!("{v:?}");
    };
    assert!(matches!(&tolerated[0], Tolerance::WidgetsReflowed { page: 0, ids } if ids.len() == n));
    assert!(matches!(&tolerated[1], Tolerance::SingleWidgetIdMissing(ids) if ids.len() == n / 2));

    // 20000 widgets that share one display id, every id gone in the read. The old matcher
    // scanned every taken target widget again for each read widget, and guessed a match.
    let n = 20_000;
    let shared = |_: usize| "widget.w".to_owned();
    let e = widget_page(n, false, shared, |i| Some(format!("u{i}")));
    let r = widget_page(n, true, shared, |_| None);
    let started = std::time::Instant::now();
    let v = run(&r, &e, &b);
    assert!(matches!(v, Verdict::Inconclusive { .. }), "{v:?}");
    eprintln!("{n} widgets with one display id: {:?}", started.elapsed());
}

// ---- the shapes of a real phone ------------------------------------------------------------

/// A date with a fraction of a second (`n`/128 s), as a phone sends `iconModDate`. It reads back
/// on every platform, so the compare runs on Windows too.
fn date(secs: u64, n: u64) -> Value {
    common::dates::portable_date(secs, n)
}

fn phone_app(n: &str, t: u64) -> Value {
    let id = format!("com.example.{n}");
    dict(vec![
        ("bundleIdentifier", s(&id)),
        ("bundleVersion", s("1.2")),
        ("displayIdentifier", s(&id)),
        ("displayName", s(n)),
        ("iconModDate", date(1_700_000_000 + t, 16 + t / 3_600)),
    ])
}

fn offloaded(n: &str) -> Value {
    dict(vec![
        ("displayIdentifier", s(&format!("com.example.{n}"))),
        ("displayName", s(n)),
    ])
}

fn web_app_shaped(n: &str) -> Value {
    dict(vec![
        ("bundleIdentifier", s("com.example.webhost")),
        ("displayIdentifier", s(&format!("com.example.webhost.{n}"))),
        ("iconLists", Value::Array(vec![])),
        ("iconType", s("app")),
    ])
}

/// A list-form layout in a real phone's shapes. `t` shifts every date. `moved` puts `p3` at the
/// end of page 1 instead of on page 0.
fn phone(t: u64, moved: bool) -> Value {
    let folder = dict(vec![
        ("displayName", s("Utilities")),
        (
            "iconLists",
            Value::Array(vec![
                Value::Array(vec![
                    phone_app("f1", t),
                    offloaded("f2"),
                    phone_app("f3", t),
                ]),
                Value::Array(vec![offloaded("f4")]),
            ]),
        ),
        ("listType", s("folder")),
    ]);
    let clip = dict(vec![
        ("displayIdentifier", s("clip.manual")),
        ("displayName", s("Manual")),
        ("iconModDate", date(1_690_000_000 + t, 7)),
        ("webClipURL", s("https://example.test/manual")),
    ]);
    let mut page0 = vec![
        phone_app("p1", t),
        phone_app("p2", t),
        folder,
        web_app_shaped("w1"),
    ];
    let mut page1 = vec![phone_app("q1", t), web_app_shaped("w2"), clip];
    if moved {
        page1.push(phone_app("p3", t));
    } else {
        page0.insert(2, phone_app("p3", t));
    }
    Value::Array(vec![
        Value::Array(vec![phone_app("d1", t), phone_app("d2", t)]),
        Value::Array(page0),
        Value::Array(page1),
    ])
}

fn binary(v: &Value) -> RawReply {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).unwrap();
    RawReply::parse(Bytes::from(out)).unwrap()
}

#[test]
fn a_correct_write_read_back_with_new_dates_matches() {
    let grid = Arc::new(Grid::default());
    let before = binary(&phone(0, false));
    let looks = Looks::new();
    let (mut session, _) = Session::read(&before, grid.clone(), &looks).unwrap();
    let p3 = ItemId::Display(did("com.example.p3"));
    let end = tidy_core::Place {
        container: tidy_core::Container::Page(session.layout().pages()[1].key()),
        index: 3,
    };
    session.move_item(&p3, end).unwrap();

    // The phone wrote the target and set new dates, with other fractions.
    let read = binary(&phone(86_400, true));
    looks.saw(&read);
    let v = session
        .compare_readback(
            &read,
            grid.clone(),
            &before,
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        )
        .unwrap();
    assert!(
        matches!(&v, Verdict::Match { tolerated, .. } if tolerated.is_empty()),
        "{v:?}"
    );
    assert!(v.held().is_some());

    // The write did not land: only the dates changed.
    let stale = binary(&phone(86_400, false));
    looks.saw(&stale);
    let v = session
        .compare_readback(
            &stale,
            grid,
            &before,
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        )
        .unwrap();
    assert_eq!(v, Verdict::Unchanged);
}
