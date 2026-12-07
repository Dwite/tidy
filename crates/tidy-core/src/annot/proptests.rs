//! Property tests of the annotation model: the stored form round-trips, simplification only
//! removes points, hit-testing agrees with the rectangles, and the context is a function of its
//! inputs.

#![allow(clippy::cast_precision_loss)]
use proptest::prelude::*;

use super::*;
use crate::id::{AnonId, DisplayId, KeyAlloc};
use crate::item::Shape;
use crate::item::WidgetSize;
use crate::testkit::{dock, folder, icon, layout, page, wid};

fn coord() -> impl Strategy<Value = f32> {
    prop_oneof![
        1 => Just(0.0f32),
        1 => Just(MAX_COORD),
        8 => 0.0f32..=MAX_COORD,
    ]
}

fn pt() -> BoxedStrategy<GridPt> {
    (coord(), coord())
        .prop_map(|(x, y)| GridPt::new(x, y).unwrap())
        .boxed()
}

fn rect() -> BoxedStrategy<GridRect> {
    (0.0f32..=16.0, 0.0f32..=16.0, 0.0f32..=16.0, 0.0f32..=16.0)
        .prop_map(|(x, y, w, h)| GridRect::new(x, y, w, h).unwrap())
        .boxed()
}

fn text() -> BoxedStrategy<Note> {
    prop_oneof![
        3 => "\\PC{0,40}",
        1 => "[\"\\\\\\n\\t@:{}\\[\\]a-z ]{0,20}",
    ]
    .prop_map(|s| Note::new(&s).unwrap())
    .boxed()
}

fn note() -> BoxedStrategy<Option<Note>> {
    proptest::option::of(text()).boxed()
}

fn surface() -> BoxedStrategy<Surface> {
    prop_oneof![
        Just(Surface::Dock),
        (1u32..6).prop_map(|n| Surface::Page(PageKey::for_test(n).unwrap())),
        (1u32..4, 0u16..2).prop_map(|(n, page)| Surface::Folder {
            folder: FolderKey::for_test(n).unwrap(),
            page,
        }),
    ]
    .boxed()
}

fn item_id() -> BoxedStrategy<ItemId> {
    prop_oneof![
        3 => "[a-z][a-z.]{0,12}".prop_map(|s| ItemId::Display(DisplayId::parse(&s).unwrap())),
        1 => "[a-z:@0-9]{1,8}".prop_map(|s| ItemId::Display(DisplayId::parse(&s).unwrap())),
        1 => (1u32..4).prop_map(|n| ItemId::Folder(FolderKey::for_test(n).unwrap())),
        1 => (any::<u128>(), 0u32..4).prop_map(|(h, o)| ItemId::Anon(AnonId::from_hash(h, o))),
    ]
    .boxed()
}

fn tone() -> BoxedStrategy<Tone> {
    prop_oneof![
        Just(Tone::Note),
        Just(Tone::Keep),
        Just(Tone::Move),
        Just(Tone::Remove)
    ]
    .boxed()
}

fn anchor() -> BoxedStrategy<Anchor> {
    prop_oneof![
        item_id().prop_map(Anchor::Item),
        (surface(), 0u8..32).prop_map(|(on, c)| Anchor::Cell {
            on,
            cell: Cell::new(c).unwrap()
        }),
        (surface(), pt()).prop_map(|(on, at)| Anchor::Point { on, at }),
    ]
    .boxed()
}

fn stroke() -> BoxedStrategy<Stroke> {
    (
        surface(),
        proptest::collection::vec(pt(), 1..300),
        any::<bool>(),
        note(),
        0.01f32..=MAX_WIDTH,
    )
        .prop_map(|(on, pts, closed, n, w)| {
            let s = Stroke::new(on, &pts, closed)
                .unwrap()
                .with_width(w)
                .unwrap();
            match n {
                Some(n) => s.with_note(n),
                None => s,
            }
        })
        .boxed()
}

fn kind() -> BoxedStrategy<AnnotationKind> {
    prop_oneof![
        (item_id(), note(), tone()).prop_map(|(item, note, tone)| AnnotationKind::Item {
            item,
            note,
            tone
        }),
        (surface(), note(), tone()).prop_map(|(on, note, tone)| AnnotationKind::Whole {
            on,
            note,
            tone
        }),
        (surface(), rect(), note(), tone()).prop_map(|(on, rect, note, tone)| {
            AnnotationKind::Region {
                on,
                rect,
                note,
                tone,
            }
        }),
        stroke().prop_map(AnnotationKind::Stroke),
        (anchor(), anchor(), note()).prop_map(|(from, to, note)| AnnotationKind::Arrow {
            from,
            to,
            note
        }),
        (surface(), pt(), text()).prop_map(|(on, at, text)| AnnotationKind::Text { on, at, text }),
    ]
    .boxed()
}

#[derive(Clone, Debug)]
enum Op {
    User(AnnotationKind),
    Assistant(AnnotationKind, Option<u8>),
    Remove(usize),
    Hide(usize),
    Retire(u8),
}

fn op() -> BoxedStrategy<Op> {
    prop_oneof![
        6 => kind().prop_map(Op::User),
        4 => (kind(), proptest::option::of(0u8..4)).prop_map(|(k, p)| Op::Assistant(k, p)),
        2 => (0usize..40).prop_map(Op::Remove),
        1 => (0usize..6).prop_map(Op::Hide),
        1 => (0u8..4).prop_map(Op::Retire),
    ]
    .boxed()
}

fn proposal(n: u8) -> ProposalId {
    ProposalId::from_bytes([n; 32])
}

fn build(ops: &[Op]) -> Annotations {
    let mut a = Annotations::new();
    for o in ops {
        match o {
            Op::User(k) => {
                let _ = a.add_user(k.clone());
            }
            Op::Assistant(k, p) => {
                let _ = a.add_assistant(k.clone(), p.map(proposal));
            }
            Op::Remove(n) => {
                let ids: Vec<MarkId> = a.iter().map(|(_, m)| m.id()).collect();
                if let Some(id) = ids.get(*n) {
                    a.remove(*id);
                }
            }
            Op::Hide(n) => {
                if let Some(l) = a.layers().get(*n) {
                    let (id, v) = (l.id(), l.visible());
                    a.set_visible(id, !v);
                }
            }
            Op::Retire(p) => {
                a.retire_proposal(&proposal(*p));
            }
        }
    }
    a
}

fn arb_annotations() -> impl Strategy<Value = Annotations> {
    proptest::collection::vec(op(), 0..30).prop_map(|ops| build(&ops))
}

/// Distance from `p` to the segment `a b`, in `f64`.
fn seg_dist(p: GridPt, a: GridPt, b: GridPt) -> f64 {
    let (px, py) = (f64::from(p.x()), f64::from(p.y()));
    let (ax, ay) = (f64::from(a.x()), f64::from(a.y()));
    let (bx, by) = (f64::from(b.x()), f64::from(b.y()));
    let (dx, dy) = (bx - ax, by - ay);
    let l2 = dx * dx + dy * dy;
    let t = if l2 == 0.0 {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / l2).clamp(0.0, 1.0)
    };
    ((px - ax - t * dx).powi(2) + (py - ay - t * dy).powi(2)).sqrt()
}

/// The 2 x 3 fixture of the hit-test property: a small widget and four icons on a 4 x 6 page.
fn test_layout() -> (Layout, PageKey) {
    let mut keys = KeyAlloc::new();
    let f = folder(&mut keys, &[&[7, 8]]);
    let pg = page(
        &mut keys,
        vec![
            wid(WidgetSize::Small, 50),
            icon(1),
            icon(2),
            crate::item::Tile::Folder(f),
            wid(WidgetSize::Medium, 51),
            icon(3),
        ],
    );
    let key = pg.key();
    (layout(dock(&[100, 101]), vec![pg]), key)
}

/// 256 cases, or `PROPTEST_CASES`.
fn config() -> ProptestConfig {
    ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(256),
        ..ProptestConfig::default()
    }
}

fn phone() -> crate::device::Udid {
    crate::device::Udid::parse("00008110-001A2B3C4D5E6F70").unwrap()
}

proptest! {
    #![proptest_config(config())]

    /// The stored form round-trips: the same resolution, every live mark as it was, and writing
    /// what was read gives the same text.
    #[test]
    fn stored_form_round_trips(a in arb_annotations()) {
        let (l, _) = test_layout();
        let json = a.to_json(&phone(), &l).unwrap();
        let back = Annotations::from_json(&json, &phone(), &l).unwrap();
        prop_assert_eq!(back.to_json(&phone(), &l).unwrap(), json.clone());
        let (ra, rb) = (a.resolve(&l), back.resolve(&l));
        prop_assert_eq!(ra.live(), rb.live());
        let gone = |r: &Resolution| r.orphans().iter().map(Orphan::mark).collect::<Vec<_>>();
        prop_assert_eq!(gone(&ra), gone(&rb));
        for r in ra.live() {
            prop_assert_eq!(a.find(r.mark()).map(|(_, m)| m), back.find(r.mark()).map(|(_, m)| m));
        }
    }

    /// A round trip keeps the id counters, so an id never comes back.
    #[test]
    fn ids_never_come_back_after_a_round_trip(a in arb_annotations(), k in kind()) {
        let mut a = a;
        let (l, _) = test_layout();
        let seen: Vec<MarkId> = a.iter().map(|(_, m)| m.id()).collect();
        let mut b = Annotations::from_json(&a.to_json(&phone(), &l).unwrap(), &phone(), &l).unwrap();
        if let (Ok(x), Ok(y)) = (a.add_user(k.clone()), b.add_user(k)) {
            prop_assert_eq!(x, y);
            prop_assert!(!seen.contains(&x));
        }
    }

    /// A document with a changed version is refused, whatever the rest.
    #[test]
    fn another_version_is_refused(a in arb_annotations(), v in 0u64..1000) {
        prop_assume!(v != 2);
        let (l, _) = test_layout();
        let json = a.to_json(&phone(), &l).unwrap()
            .replacen("\"version\":2", &format!("\"version\":{v}"), 1);
        prop_assert_eq!(
            Annotations::from_json(&json, &phone(), &l).unwrap_err(),
            DiskError::UnknownVersion(v)
        );
    }

    /// Simplification never adds a point, keeps both ends, keeps the order, and leaves no
    /// dropped point farther than `eps` from the result.
    #[test]
    fn simplify_only_removes_points(
        pts in proptest::collection::vec(pt(), 0..200),
        eps in prop_oneof![Just(0.0f32), 0.0f32..4.0, Just(f32::NAN), Just(-1.0f32)],
    ) {
        let out = simplify(&pts, eps).unwrap();
        prop_assert!(out.len() <= pts.len());
        prop_assert_eq!(out.first(), pts.first());
        prop_assert_eq!(out.last(), pts.last());
        // A subsequence, in order.
        let mut at = 0;
        for o in &out {
            let found = pts[at..].iter().position(|p| p == o);
            prop_assert!(found.is_some(), "{o:?} is not a later point of the input");
            at += found.unwrap() + 1;
        }
        // Every original point is within eps of the simplified line.
        let eps = if eps.is_finite() && eps > 0.0 { f64::from(eps) } else { 0.0 };
        for p in &pts {
            let d = if out.len() == 1 {
                seg_dist(*p, out[0], out[0])
            } else {
                out.windows(2).map(|w| seg_dist(*p, w[0], w[1])).fold(f64::INFINITY, f64::min)
            };
            prop_assert!(d <= eps + 1e-4, "{p:?} is {d} from the line, eps {eps}");
        }
    }

    /// The same input gives the same output.
    #[test]
    fn simplify_is_deterministic(pts in proptest::collection::vec(pt(), 0..200), eps in 0.0f32..2.0) {
        prop_assert_eq!(simplify(&pts, eps).unwrap(), simplify(&pts, eps).unwrap());
    }

    /// A stroke keeps its ends and the cap.
    #[test]
    fn a_stroke_keeps_its_ends_and_the_cap(
        pts in proptest::collection::vec(pt(), 1..=MAX_RAW_POINTS.min(1500)),
        closed in any::<bool>(),
    ) {
        let s = Stroke::new(Surface::Dock, &pts, closed).unwrap();
        prop_assert!(!s.points().is_empty() && s.points().len() <= MAX_STROKE_POINTS);
        prop_assert!(s.points().len() <= pts.len());
        prop_assert_eq!(s.points().first(), pts.first());
        prop_assert_eq!(s.points().last(), pts.last());
        if closed && pts.len() >= 3 {
            prop_assert!(s.points().len() >= 3, "a loop stays a loop");
        }
    }

    /// A rectangle's `contains` and a region's cover use one edge rule.
    #[test]
    fn a_region_covers_what_its_rect_contains(r in rect()) {
        let (l, key) = test_layout();
        let g = Geometry::of_surface(&l, Surface::Page(key)).unwrap();
        let cover = g.in_rect(r);
        for s in g.slots() {
            let c = s.rect();
            let centre = GridPt::new(c.x() + c.w() / 2.0, c.y() + c.h() / 2.0).unwrap();
            prop_assert_eq!(r.contains(centre), cover.contains(s.item()), "{:?}", s.item());
        }
    }

    /// A clamped point is a point the reader takes.
    #[test]
    fn a_clamped_point_is_valid(
        x in prop_oneof![any::<f32>(), -100.0f32..300.0],
        y in prop_oneof![any::<f32>(), -100.0f32..300.0],
        cols in any::<u8>(),
        rows in any::<u8>(),
    ) {
        let q = GridPt::clamped(x, y, cols, rows);
        prop_assert!(GridPt::new(q.x(), q.y()).is_ok(), "{q:?}");
    }

    /// A hit is consistent with the rectangles: an item hit has the point in its rectangle, and a
    /// free cell has the point in no rectangle's interior.
    #[test]
    fn a_hit_agrees_with_the_rectangles(x in 0.0f32..=4.0, y in 0.0f32..=6.0) {
        let (l, key) = test_layout();
        let g = Geometry::of_surface(&l, Surface::Page(key)).unwrap();
        let at = GridPt::new(x, y).unwrap();
        match g.hit(at) {
            Hit::Item(id) => {
                let r = g.slot_of(&id).unwrap().rect();
                prop_assert!(r.contains(at), "{at:?} is not in {r:?}");
            }
            Hit::Empty(cell) => {
                prop_assert!(cell.get() < 24);
                for s in g.slots() {
                    let r = s.rect();
                    let inside = x > r.x() && x < r.x() + r.w() && y > r.y() && y < r.y() + r.h();
                    prop_assert!(!inside, "{at:?} is inside {r:?} but the cell is free");
                }
            }
            Hit::Outside => prop_assert!(false, "{at:?} is on the page"),
        }
    }

    /// What a stroke covers is on the surface, once each, in tile order.
    #[test]
    fn a_cover_is_a_subsequence_of_the_tiles(
        pts in proptest::collection::vec(pt(), 0..40),
        closed in any::<bool>(),
    ) {
        let (l, key) = test_layout();
        let g = Geometry::of_surface(&l, Surface::Page(key)).unwrap();
        let cover = g.covered_by(&pts, closed);
        let order: Vec<&ItemId> = g.slots().iter().map(Slot::item).collect();
        let mut at = 0;
        for c in &cover {
            let found = order[at..].iter().position(|i| *i == c);
            prop_assert!(found.is_some());
            at += found.unwrap() + 1;
        }
    }

    /// The context is a function of the marks and the layout: valid JSON, the same twice, and a
    /// mark is either live or an orphan.
    #[test]
    fn the_context_is_deterministic(a in arb_annotations()) {
        let (l, _) = test_layout();
        let limits = ContextLimits::default();
        let json = a.context(&l, &limits).to_json();
        prop_assert_eq!(&json, &a.context(&l, &limits).to_json());
        prop_assert!(json.len() <= limits.max_bytes);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let shown: usize = a.layers().iter().filter(|l| l.visible()).map(|l| l.marks().len()).sum();
        let listed = v["marks"].as_array().unwrap().len()
            + v["orphans"].as_array().unwrap().len()
            + usize::try_from(v["omitted"].as_u64().unwrap()).unwrap();
        prop_assert_eq!(shown, listed);
        let r = a.resolve(&l);
        prop_assert_eq!(r.live().len() + r.orphans().len(), a.len());
    }
}

#[test]
fn shape_table_matches_the_slot_rects() {
    // The geometry's widget sizes are the footprint table's.
    for (s, w, h) in [
        (Shape::S1x1, 1.0, 1.0),
        (Shape::W2x2, 2.0, 2.0),
        (Shape::W4x2, 4.0, 2.0),
        (Shape::W4x4, 4.0, 4.0),
    ] {
        let (cw, ch) = s.size();
        assert_eq!((f32::from(cw), f32::from(ch)), (w, h));
    }
}
