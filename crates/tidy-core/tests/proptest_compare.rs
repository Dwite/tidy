//! O§13 invariant 7: `compare(t, t, b)` is `Match` with no tolerance, and any perturbation of the
//! target outside the tolerances is a `Mismatch` (or `Unchanged`, when it equals `before`).
//!
//! Also: the verdict kinds partition the inputs as the module docs say, a stray web clip on an
//! existing page never makes a mismatch, and the fingerprint follows the canonical form. States
//! are synthetic and go through the real decoder, so locked pages and view-only layouts come up.
#![allow(clippy::many_single_char_names)]

mod common;

use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;
use tidy_core::{BundleId, ReadbackPolicy, Verdict, WriteFacts, canon, compare, fingerprint};

use common::xml::{It, Spec, app, clip, folder, off, stack, web_app, widget_with};

// ---- generators --------------------------------------------------------------------------

/// A tile kind. Names are given when the spec is built, so they are unique.
#[derive(Clone, Debug)]
enum K {
    App,
    Offloaded,
    Clip,
    WebApp,
    Widget(&'static str, bool),
    Stack,
    Folder(Vec<usize>),
}

fn arb_k() -> impl Strategy<Value = K> {
    prop_oneof![
        10 => Just(K::App),
        1 => Just(K::Offloaded),
        1 => Just(K::Clip),
        1 => Just(K::WebApp),
        1 => any::<bool>().prop_map(|u| K::Widget("small", u)),
        1 => any::<bool>().prop_map(|u| K::Widget("medium", u)),
        1 => Just(K::Stack),
        2 => prop::collection::vec(1usize..5, 1..3).prop_map(K::Folder),
    ]
}

fn arb_dock_k() -> impl Strategy<Value = K> {
    prop_oneof![
        8 => Just(K::App),
        1 => prop::collection::vec(1usize..4, 1..2).prop_map(K::Folder),
    ]
}

fn build(dock: &[K], pages: &[Vec<K>]) -> Spec {
    let mut n = 0u32;
    let mut item = |k: &K| -> It {
        n += 1;
        match k {
            K::App => app(&format!("n{n}")),
            K::Offloaded => off(&format!("n{n}")),
            K::Clip => clip(&format!("n{n}")),
            K::WebApp => web_app(&format!("n{n}")),
            K::Widget(size, unique) => {
                let u = unique.then(|| format!("u{n}"));
                widget_with(&format!("n{n}"), size, u.as_deref(), None)
            }
            K::Stack => stack(
                &format!("n{n}"),
                &[&format!("e{n}a"), &format!("e{n}b")],
                None,
            ),
            K::Folder(sizes) => {
                let pages: Vec<Vec<String>> = sizes
                    .iter()
                    .enumerate()
                    .map(|(p, c)| (0..*c).map(|i| format!("n{n}p{p}c{i}")).collect())
                    .collect();
                let refs: Vec<Vec<&str>> = pages
                    .iter()
                    .map(|p| p.iter().map(String::as_str).collect())
                    .collect();
                let slices: Vec<&[&str]> = refs.iter().map(Vec::as_slice).collect();
                folder(&format!("Folder {n}"), &slices)
            }
        }
    };
    let dock: Vec<It> = dock.iter().map(&mut item).collect();
    let pages: Vec<Vec<It>> = pages
        .iter()
        .map(|p| p.iter().map(&mut item).collect())
        .collect();
    Spec::new(dock, pages)
}

fn arb_spec() -> impl Strategy<Value = Spec> {
    (
        prop::collection::vec(arb_dock_k(), 0..5),
        prop::collection::vec(prop::collection::vec(arb_k(), 1..9), 1..5),
    )
        .prop_map(|(d, p)| build(&d, &p))
}

fn arb_facts() -> impl Strategy<Value = WriteFacts> {
    (
        prop::collection::vec("[a-z]{1,4}", 0..4),
        prop::collection::vec("[a-z]{1,4}", 0..4),
    )
        .prop_map(|(i, v)| {
            let b = |s: &String| BundleId::parse(&format!("com.example.{s}")).unwrap();
            WriteFacts::new(i.iter().map(b), v.iter().map(b))
        })
}

/// Facts that name `ign1` as an app the write put in `ignored`.
fn facts_with_ignored() -> WriteFacts {
    let ign = BundleId::parse("com.example.ign1").unwrap();
    WriteFacts::new([ign.clone()], [ign])
}

fn policy(strict: bool) -> ReadbackPolicy {
    if strict {
        ReadbackPolicy::strict()
    } else {
        ReadbackPolicy::default()
    }
}

// ---- perturbations outside every tolerance -------------------------------------------------

#[derive(Clone, Debug)]
enum Perturb {
    SwapNonWidgets { page: usize, a: usize, b: usize },
    RemoveTile { page: usize, at: usize },
    AddIgnoredApp { page: usize },
    AddToDock,
    RenameFolder { page: usize, at: usize },
    DropFolderChild { page: usize, at: usize },
    ClipOnNewPage,
    DropLastPage,
    ChangeWidgetId { page: usize, at: usize },
    ClipInFolder { page: usize, at: usize },
    AddOffloaded { page: usize },
    SwapDock { a: usize, b: usize },
}

fn arb_perturb() -> impl Strategy<Value = Perturb> {
    let i = || 0usize..16;
    prop_oneof![
        (i(), i(), i()).prop_map(|(page, a, b)| Perturb::SwapNonWidgets { page, a, b }),
        (i(), i()).prop_map(|(page, at)| Perturb::RemoveTile { page, at }),
        i().prop_map(|page| Perturb::AddIgnoredApp { page }),
        Just(Perturb::AddToDock),
        (i(), i()).prop_map(|(page, at)| Perturb::RenameFolder { page, at }),
        (i(), i()).prop_map(|(page, at)| Perturb::DropFolderChild { page, at }),
        Just(Perturb::ClipOnNewPage),
        Just(Perturb::DropLastPage),
        (i(), i()).prop_map(|(page, at)| Perturb::ChangeWidgetId { page, at }),
        (i(), i()).prop_map(|(page, at)| Perturb::ClipInFolder { page, at }),
        i().prop_map(|page| Perturb::AddOffloaded { page }),
        (i(), i()).prop_map(|(a, b)| Perturb::SwapDock { a, b }),
    ]
}

fn is_widget(t: &It) -> bool {
    matches!(t, It::Widget { .. } | It::Stack { .. })
}

/// The perturbed spec, or `None` when the perturbation does not apply to this one.
fn apply(p: &Perturb, t: &Spec) -> Option<Spec> {
    let mut s = t.clone();
    match p {
        Perturb::SwapNonWidgets { page, a, b } => {
            let pg = s.pages.get_mut(page % t.pages.len())?;
            let idx: Vec<usize> = (0..pg.len()).filter(|i| !is_widget(&pg[*i])).collect();
            if idx.len() < 2 {
                return None;
            }
            let (x, y) = (idx[a % idx.len()], idx[b % idx.len()]);
            if x == y {
                return None;
            }
            pg.swap(x, y);
        }
        Perturb::RemoveTile { page, at } => {
            let pg = s.pages.get_mut(page % t.pages.len())?;
            let at = at % pg.len();
            pg.remove(at);
        }
        Perturb::AddIgnoredApp { page } => {
            let n = s.pages.len();
            s.pages[page % n].push(app("ign1"));
        }
        Perturb::AddToDock => s.dock.push(app("dockextra")),
        Perturb::RenameFolder { page, at } => {
            let pg = s.pages.get_mut(page % t.pages.len())?;
            let at = at % pg.len();
            match &mut pg[at] {
                It::Folder { name, .. } => name.push('!'),
                _ => return None,
            }
        }
        Perturb::DropFolderChild { page, at } => {
            let pg = s.pages.get_mut(page % t.pages.len())?;
            let at = at % pg.len();
            match &mut pg[at] {
                It::Folder { pages, .. } if pages[0].len() >= 2 => {
                    pages[0].pop();
                }
                _ => return None,
            }
        }
        Perturb::ClipOnNewPage => s.pages.push(vec![clip("stray")]),
        Perturb::DropLastPage => {
            if s.pages.len() < 2 {
                return None;
            }
            s.pages.pop();
        }
        Perturb::ChangeWidgetId { page, at } => {
            let pg = s.pages.get_mut(page % t.pages.len())?;
            let at = at % pg.len();
            match &mut pg[at] {
                It::Widget {
                    unique: unique @ Some(_),
                    ..
                } => *unique = Some("other".to_owned()),
                _ => return None,
            }
        }
        Perturb::ClipInFolder { page, at } => {
            let pg = s.pages.get_mut(page % t.pages.len())?;
            let at = at % pg.len();
            match &mut pg[at] {
                It::Folder { pages, .. } => pages[0].push("clip:stray".to_owned()),
                _ => return None,
            }
        }
        Perturb::AddOffloaded { page } => {
            let n = s.pages.len();
            s.pages[page % n].push(off("late"));
        }
        Perturb::SwapDock { a, b } => {
            if s.dock.len() < 2 {
                return None;
            }
            let n = s.dock.len();
            let (x, y) = (a % n, b % n);
            if x == y {
                return None;
            }
            s.dock.swap(x, y);
        }
    }
    Some(s)
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(256),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..ProptestConfig::default()
    })]

    /// `compare(t, t, b)` is `Match` with no tolerance, whatever `before` and the facts are.
    #[test]
    fn the_target_read_back_is_an_exact_match(
        t in arb_spec(), b in arb_spec(), f in arb_facts(), strict in any::<bool>(),
    ) {
        let (t, b) = (t.layout(), b.layout());
        let v = compare(&t, &t, &b, &f, &policy(strict));
        let exact = matches!(&v, Verdict::Match { tolerated, .. } if tolerated.is_empty());
        prop_assert!(exact, "{:?}", v);
        prop_assert!(v.holds_target());
    }

    /// Any perturbation outside the tolerances is a mismatch, unless it equals `before`.
    #[test]
    fn a_perturbation_outside_the_tolerances_is_a_mismatch(
        t in arb_spec(), b in arb_spec(), p in arb_perturb(), strict in any::<bool>(),
    ) {
        let Some(perturbed) = apply(&p, &t) else { return Ok(()); };
        let (tl, pl, bl) = (t.layout(), perturbed.layout(), b.layout());
        // `ign1` is in the write's `ignored`; every other app is unknown to the inventory.
        let v = compare(&pl, &tl, &bl, &facts_with_ignored(), &policy(strict));
        if canon(&pl) == canon(&bl) {
            prop_assert_eq!(v, Verdict::Unchanged);
        } else {
            prop_assert!(matches!(v, Verdict::Mismatch(_)), "{:?} gave {:?}", p, v);
        }
    }

    /// A perturbation of the target away from `before` is a mismatch even when `before` is the
    /// target itself (a plan that changes nothing, then a wrong read).
    #[test]
    fn a_wrong_read_of_a_no_op_plan_is_a_mismatch(
        t in arb_spec(), p in arb_perturb(),
    ) {
        let Some(perturbed) = apply(&p, &t) else { return Ok(()); };
        let (tl, pl) = (t.layout(), perturbed.layout());
        let v = compare(&pl, &tl, &tl, &facts_with_ignored(), &ReadbackPolicy::default());
        prop_assert!(matches!(v, Verdict::Mismatch(_)), "{:?} gave {:?}", p, v);
    }

    /// A stray web clip on an existing page is never a mismatch. It is `Match`, or
    /// `Inconclusive` when `before` is within tolerance of the target too (G9).
    #[test]
    fn a_stray_clip_on_an_existing_page_is_never_a_mismatch(
        t in arb_spec(), b in arb_spec(), page in 0usize..16,
    ) {
        let mut r = t.clone();
        let n = r.pages.len();
        r.pages[page % n].push(clip("stray"));
        let v = compare(&r.layout(), &t.layout(), &b.layout(), &WriteFacts::default(), &ReadbackPolicy::default());
        prop_assert!(
            !matches!(v, Verdict::Mismatch(_)),
            "a stray clip gave {:?}", v
        );
    }

    /// The four verdicts follow the order of the checks.
    #[test]
    fn verdicts_follow_the_order_of_the_checks(
        r in arb_spec(), e in arb_spec(), b in arb_spec(), f in arb_facts(),
    ) {
        let (rl, el, bl) = (r.layout(), e.layout(), b.layout());
        let v = compare(&rl, &el, &bl, &f, &ReadbackPolicy::default());
        let (rc, ec, bc) = (canon(&rl), canon(&el), canon(&bl));
        if rc == ec {
            let exact = matches!(&v, Verdict::Match { tolerated, .. } if tolerated.is_empty());
            prop_assert!(exact, "{:?}", v);
        } else if rc == bc {
            prop_assert_eq!(v, Verdict::Unchanged);
        } else {
            prop_assert!(!matches!(v, Verdict::Unchanged), "{:?}", v);
        }
    }

    /// `holds_target` is true only for `Match`, and a `Match` is never the `before` read (G9).
    #[test]
    fn a_match_is_never_the_before_read(
        r in arb_spec(), e in arb_spec(), b in arb_spec(), f in arb_facts(),
    ) {
        let (rl, el, bl) = (r.layout(), e.layout(), b.layout());
        let v = compare(&rl, &el, &bl, &f, &ReadbackPolicy::default());
        prop_assert_eq!(v.holds_target(), matches!(v, Verdict::Match { .. }));
        if v.holds_target() && canon(&el) != canon(&bl) {
            prop_assert_ne!(canon(&rl), canon(&bl));
        }
    }

    /// Strict mode never tolerates more than the default.
    #[test]
    fn strict_mode_is_never_looser(
        r in arb_spec(), e in arb_spec(), b in arb_spec(), f in arb_facts(),
    ) {
        let (rl, el, bl) = (r.layout(), e.layout(), b.layout());
        let strict = compare(&rl, &el, &bl, &f, &ReadbackPolicy::strict());
        if strict.holds_target() {
            let loose = compare(&rl, &el, &bl, &f, &ReadbackPolicy::default());
            let ok = loose.holds_target() || matches!(loose, Verdict::Inconclusive { .. });
            prop_assert!(ok, "{:?}", loose);
        }
    }

    /// The fingerprint is a function of the canonical form.
    #[test]
    fn fingerprint_follows_the_canonical_form(a in arb_spec(), b in arb_spec()) {
        let (ca, cb) = (canon(&a.layout()), canon(&b.layout()));
        prop_assert_eq!(fingerprint(&ca) == fingerprint(&cb), ca == cb);
    }
}
