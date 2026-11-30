//! Bench skeleton for PR 3: `canon`, `fingerprint` and `compare` on a 15-page layout
//! (O§12 row 3), and key matching and `compare` on 15 pages of 300 folders. No target numbers.
//! Run `cargo bench -p tidy-core --bench compare`.
//! States are synthetic and come from `tests/common/synth.rs`.

#[path = "../tests/common/synth.rs"]
mod synth;

use std::hint::black_box;
use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use synth::{Shape, reply, state};
use tidy_core::{Grid, ReadbackPolicy, WriteFacts, canon, compare, fingerprint};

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

/// 15 pages of 20 folders of 2 apps: 300 folders.
fn three_hundred_folders() -> Vec<Vec<Shape>> {
    (0..15)
        .map(|_| (0..20).map(|_| Shape::Folder(vec![2])).collect())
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

    // Every folder of a re-read is a key-matching candidate of the base's folders.
    let pages = three_hundred_folders();
    let folders = reply(&dock, &pages);
    let mut session = state(&dock, &pages);
    c.bench_function("reread/300_folders", |b| {
        b.iter(|| session.reread(black_box(&folders), Arc::new(Grid::default())));
    });
    let layout = session.layout().clone();
    let fewer = state(&dock, &pages[..14]).layout().clone();
    c.bench_function("compare/mismatch_300_folders", |b| {
        b.iter(|| compare(black_box(&fewer), &layout, &layout, &facts, &policy));
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
