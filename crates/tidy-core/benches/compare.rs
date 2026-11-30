//! Bench skeleton for PR 3: `canon`, `fingerprint` and `compare` on a 15-page layout
//! (O§12 row 3). No target numbers. Run `cargo bench -p tidy-core --bench compare`.
//! States are synthetic and come from `tests/common/synth.rs`.

#[path = "../tests/common/synth.rs"]
mod synth;

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use synth::{Shape, state};
use tidy_core::{ReadbackPolicy, WriteFacts, canon, compare, fingerprint};

/// 15 pages of 20 apps, a medium widget on every third page and a folder on every fourth.
fn fifteen_pages() -> Vec<Vec<Shape>> {
    (0..15)
        .map(|p| {
            let mut v: Vec<Shape> = (0..if p % 3 == 0 { 12 } else { 20 })
                .map(|_| Shape::App)
                .collect();
            if p % 3 == 0 {
                v.push(Shape::Widget("medium"));
            }
            if p % 4 == 0 {
                v.push(Shape::Folder(vec![5, 3]));
            }
            v
        })
        .collect()
}

fn bench(c: &mut Criterion) {
    let dock = [Shape::App, Shape::App, Shape::App];
    let layout = state(&dock, &fifteen_pages()).layout().clone();
    let other = state(&dock, &fifteen_pages()[..14]).layout().clone();

    c.bench_function("canon/15_pages", |b| b.iter(|| canon(black_box(&layout))));
    let cn = canon(&layout);
    c.bench_function("fingerprint/15_pages", |b| {
        b.iter(|| fingerprint(black_box(&cn)));
    });

    let facts = WriteFacts::default();
    let policy = ReadbackPolicy::default();
    c.bench_function("compare/exact_15_pages", |b| {
        b.iter(|| compare(&layout, &layout, black_box(&other), &facts, &policy));
    });
    c.bench_function("compare/mismatch_15_pages", |b| {
        b.iter(|| compare(black_box(&other), &layout, &layout, &facts, &policy));
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
