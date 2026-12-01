//! Bench skeleton for PR 3: `canon`, `fingerprint` and the readback compare on a 15-page layout
//! (O§12 row 3), key matching and the compare on 15 pages of 300 folders, and the widget reflow
//! transform on one page of 2000 widgets. No target numbers. The compare runs as the app runs
//! it, through `Session::compare_readback`, so each one also hashes the reply once (the proof
//! and the last-answer check).
//! Run `cargo bench -p tidy-core --bench compare`.
//! States are synthetic and come from `tests/common/synth.rs`.

#[path = "../tests/common/synth.rs"]
mod synth;

use std::hint::black_box;
use std::sync::Arc;

use bytes::Bytes;
use criterion::{Criterion, criterion_group, criterion_main};
use plist::{Dictionary, Value};
use synth::{Shape, reply, state};
use tidy_core::{
    Grid, Looks, RawReply, ReadbackPolicy, Session, Verdict, WriteFacts, canon, fingerprint,
};

/// A session whose draft is `expect`, and `read` as its phone's last answer.
struct Readback {
    session: Session,
    read: RawReply,
}

impl Readback {
    fn new(expect: &RawReply, read: &RawReply) -> Self {
        let looks = Looks::new();
        let (session, _) = Session::read(expect, Arc::new(Grid::default()), &looks).unwrap();
        looks.saw(read);
        Self {
            session,
            read: read.clone(),
        }
    }

    fn judge(&mut self, before: &RawReply, f: &WriteFacts, p: ReadbackPolicy) -> Verdict {
        self.session
            .compare_readback(&self.read, Arc::new(Grid::default()), before, f, &p)
            .unwrap()
    }
}

/// A list-form reply with an empty dock and one page of `n` small widgets with their own ids.
/// The read lists them in reverse, and every other one lost its `uniqueIdentifier` (P25, P26).
fn widget_page(n: usize, read: bool) -> RawReply {
    let widget = |i: usize| {
        let mut d = Dictionary::new();
        d.insert("elementType".into(), "widget".into());
        d.insert("displayIdentifier".into(), format!("widget.w{i}").into());
        d.insert("gridSize".into(), "small".into());
        if !read || i.is_multiple_of(2) {
            d.insert("uniqueIdentifier".into(), format!("u{i}").into());
        }
        Value::Dictionary(d)
    };
    let mut page: Vec<Value> = (0..n).map(widget).collect();
    if read {
        page.reverse();
    }
    let root = Value::Array(vec![Value::Array(vec![]), Value::Array(page)]);
    let mut out = Vec::new();
    root.to_writer_binary(&mut out).unwrap();
    RawReply::parse(Bytes::from(out)).unwrap()
}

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
    let full = reply(&dock, &fifteen_pages());
    assert_eq!(*Readback::new(&full, &full).session.layout(), layout);
    let other = reply(&dock, &fifteen_pages()[..14]);

    c.bench_function("canon/15_pages", |b| b.iter(|| canon(black_box(&layout))));
    let cn = canon(&layout);
    c.bench_function("fingerprint/15_pages", |b| {
        b.iter(|| fingerprint(black_box(&cn)));
    });

    let facts = WriteFacts::default();
    let policy = ReadbackPolicy::default();
    let mut exact = Readback::new(&full, &full);
    c.bench_function("compare/exact_15_pages", |b| {
        b.iter(|| exact.judge(black_box(&other), &facts, policy));
    });
    let mut mismatch = Readback::new(&full, &other);
    c.bench_function("compare/mismatch_15_pages", |b| {
        b.iter(|| mismatch.judge(black_box(&full), &facts, policy));
    });

    let target = widget_page(2000, false);
    let reflowed = widget_page(2000, true);
    let before = reply(&dock, &fifteen_pages()[..1]);
    let mut reflow = Readback::new(&target, &reflowed);
    c.bench_function("compare/reflow_2000_widgets", |b| {
        b.iter(|| reflow.judge(black_box(&before), &facts, policy));
    });

    // Every folder of a re-read is a key-matching candidate of the base's folders.
    let pages = three_hundred_folders();
    let folders = reply(&dock, &pages);
    let mut session = state(&dock, &pages);
    c.bench_function("reread/300_folders", |b| {
        b.iter(|| session.reread(black_box(&folders), Arc::new(Grid::default())));
    });
    let fewer = reply(&dock, &pages[..14]);
    let mut few = Readback::new(&folders, &fewer);
    c.bench_function("compare/mismatch_300_folders", |b| {
        b.iter(|| few.judge(black_box(&folders), &facts, policy));
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
