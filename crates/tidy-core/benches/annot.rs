//! Benches for PR 17 (O§12 row 7): hit-testing a full page, `covered_by` and `simplify` on long
//! strokes, and the resolve and context of a full layer.
//!
//! No target numbers. Run `cargo bench -p tidy-core --bench annot` to measure on the current
//! machine. States are synthetic and come from `tests/common/synth.rs`.
#![allow(clippy::cast_precision_loss)] // sizes here are small

#[path = "../tests/common/synth.rs"]
mod synth;

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use synth::{Shape, state};
use tidy_core::annot::{MAX_MARKS_PER_LAYER, MAX_RAW_POINTS, simplify};
use tidy_core::{
    AnnotationKind, Annotations, ContextLimits, Geometry, GridPt, GridRect, Layout, Stroke,
    Surface, Tone, Udid,
};

/// 24 icons fill a 4 x 6 page: the worst case for a hit, with an item under every point.
fn full_page() -> Layout {
    let page: Vec<Shape> = (0..24).map(|_| Shape::App).collect();
    state(&[], &[page]).layout().clone()
}

/// A page of mixed footprints: two widgets, folders and icons.
fn mixed_page() -> Layout {
    let mut page = vec![Shape::Widget("medium"), Shape::Widget("small")];
    page.extend((0..4).map(|_| Shape::Folder(vec![3])));
    page.extend((0..6).map(|_| Shape::App));
    state(&[], &[page]).layout().clone()
}

fn pt(x: f32, y: f32) -> GridPt {
    GridPt::new(x, y).expect("a point")
}

/// A wandering line of `n` points over a 4 x 6 page.
fn wander(n: usize) -> Vec<GridPt> {
    (0..n)
        .map(|i| {
            let t = i as f32 / n as f32;
            pt(2.0 + 1.9 * (t * 25.0).sin(), 3.0 + 2.9 * (t * 17.0).cos())
        })
        .collect()
}

fn bench_hit(c: &mut Criterion) {
    for (name, l) in [("full", full_page()), ("mixed", mixed_page())] {
        let key = l.pages()[0].key();
        c.bench_function(&format!("annot/geometry/{name}"), |b| {
            b.iter(|| Geometry::of_surface(black_box(&l), Surface::Page(key)).expect("geometry"));
        });
        let g = Geometry::of_surface(&l, Surface::Page(key)).expect("geometry");
        // A 16 x 24 sweep: every cell four times.
        let sweep: Vec<GridPt> = (0..24)
            .flat_map(|r| (0..16).map(move |c| pt(c as f32 * 0.25 + 0.1, r as f32 * 0.25 + 0.1)))
            .collect();
        c.bench_function(&format!("annot/hit/{name}/384 points"), |b| {
            b.iter(|| {
                sweep
                    .iter()
                    .filter(|p| matches!(g.hit(**p), tidy_core::Hit::Item(_)))
                    .count()
            });
        });
        for n in [16, 128] {
            let line = wander(n);
            c.bench_function(&format!("annot/covered_by/{name}/open {n}"), |b| {
                b.iter(|| g.covered_by(black_box(&line), false));
            });
            c.bench_function(&format!("annot/covered_by/{name}/closed {n}"), |b| {
                b.iter(|| g.covered_by(black_box(&line), true));
            });
        }
    }
}

fn bench_simplify(c: &mut Criterion) {
    let long = wander(MAX_RAW_POINTS);
    c.bench_function("annot/simplify/4096", |b| {
        b.iter(|| simplify(black_box(&long), 0.05).expect("under the cap"));
    });
    c.bench_function("annot/stroke_new/4096", |b| {
        b.iter(|| Stroke::new(Surface::Dock, black_box(&long), false).expect("a stroke"));
    });
}

fn bench_layer(c: &mut Criterion) {
    let l = mixed_page();
    let key = l.pages()[0].key();
    let on = Surface::Page(key);
    let mut a = Annotations::new();
    let line = wander(40);
    for i in 0..MAX_MARKS_PER_LAYER {
        let kind = match i % 3 {
            0 => AnnotationKind::Stroke(Stroke::new(on, &line, i % 2 == 0).expect("a stroke")),
            1 => AnnotationKind::Region {
                on,
                rect: GridRect::new(0.0, 0.0, 2.0, 2.0).expect("a rect"),
                note: None,
                tone: Tone::Note,
            },
            _ => AnnotationKind::Whole {
                on,
                note: None,
                tone: Tone::Keep,
            },
        };
        a.add_user(kind).expect("room");
    }
    c.bench_function("annot/resolve/256 marks", |b| {
        b.iter(|| a.resolve(black_box(&l)));
    });
    let limits = ContextLimits::default();
    c.bench_function("annot/context/256 marks", |b| {
        b.iter(|| a.context(black_box(&l), &limits).to_json());
    });
    let phone = Udid::parse("00008110-001A2B3C4D5E6F70").expect("a UDID");
    let json = a.to_json(&phone, &l).expect("under the cap");
    c.bench_function("annot/to_json/256 marks", |b| {
        b.iter(|| a.to_json(&phone, &l).expect("under the cap"));
    });
    c.bench_function("annot/from_json/256 marks", |b| {
        b.iter(|| Annotations::from_json(black_box(&json), &phone, &l).expect("reads"));
    });
}

criterion_group!(benches, bench_hit, bench_simplify, bench_layer);
criterion_main!(benches);
