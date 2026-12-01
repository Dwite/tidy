//! Benches for PR 6 (O§12, rows 2 and 6): `validate` cold and cached, and `build_payload`.
//!
//! The layout has 15 pages with 20 folders each, so 300 folders and 900 apps, and a dock of 4.
//! No target numbers. Run `cargo bench -p tidy-core --bench payload` to measure on this machine.
//! States are synthetic and come from `tests/common/synth.rs`.

#[path = "../tests/common/synth.rs"]
mod synth;

use std::fmt::Write as _;
use std::hint::black_box;
use std::sync::Arc;

use bytes::Bytes;
use criterion::{Criterion, criterion_group, criterion_main};
use synth::{Shape, reply};
use tidy_core::{
    Container, Grid, HelperList, ItemId, Layout, PageUuid, Place, RawInventory, RawMessage,
    RawReply, Session, Source, Udid, Validator, WireFlags, WriteContext, build_payload,
    decode_inventory, validate,
};

const PAGES: usize = 15;
const FOLDERS_PER_PAGE: usize = 20;

fn source() -> RawReply {
    let dock: Vec<Shape> = (0..4).map(|_| Shape::App).collect();
    let pages: Vec<Vec<Shape>> = (0..PAGES)
        .map(|_| {
            (0..FOLDERS_PER_PAGE)
                .map(|_| Shape::Folder(vec![3]))
                .collect()
        })
        .collect();
    reply(&dock, &pages)
}

/// Every app of `layout`, plus 100 that are in the library.
fn inventory(layout: &Layout) -> tidy_core::Inventory {
    let mut ids: Vec<String> = Vec::new();
    let mut icon = |i: &tidy_core::Icon| {
        if let ItemId::Display(d) = i.id() {
            ids.push(d.as_str().to_owned());
        }
    };
    for t in layout.dock() {
        match t {
            tidy_core::DockTile::Icon(i) => icon(i),
            tidy_core::DockTile::Folder(f) => f.icons().for_each(&mut icon),
        }
    }
    for p in layout.pages() {
        for t in p.tiles() {
            match t {
                tidy_core::Tile::Icon(i) => icon(i),
                tidy_core::Tile::Folder(f) => f.icons().for_each(&mut icon),
                _ => {}
            }
        }
    }
    ids.extend((1..=100).map(|n| format!("com.example.library{n}")));
    let entries = ids.iter().fold(String::new(), |mut out, id| {
        let _ = write!(
            out,
            "<key>{id}</key><dict><key>CFBundleIdentifier</key><string>{id}</string>\
             <key>ApplicationType</key><string>User</string></dict>"
        );
        out
    });
    let doc = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
         <key>Status</key><string>Complete</string>\
         <key>LookupResult</key><dict>{entries}</dict></dict></plist>"
    );
    let raw = RawMessage::parse(Bytes::from(doc)).expect("the inventory parses");
    let raw = RawInventory::new(raw.clone(), &raw).expect("the inventory is complete");
    decode_inventory(&raw, &HelperList::default()).expect("it decodes")
}

fn bench(c: &mut Criterion) {
    let reply = source();
    let session = Session::read(&reply, Arc::new(Grid::default()), &tidy_core::Looks::new())
        .expect("the state decodes")
        .0;
    let layout = session.base().clone();
    assert_eq!(layout.pages().len(), PAGES);
    let inv = inventory(&layout);
    let udid = Udid::parse("00000000-0000000000000000").unwrap();
    let grid = Grid::default();
    let flags = WireFlags::default();
    let cx = WriteContext {
        source: Source::of(&udid, &session),
        inventory: &inv,
        grid: &grid,
        flags: &flags,
    };

    // One app moves from the first page to the last: two pages change.
    let item: ItemId = match &layout.pages()[0].tiles()[0] {
        tidy_core::Tile::Folder(f) => f.icons().next().expect("a folder child").id().clone(),
        other => panic!("expected a folder, got {other:?}"),
    };
    let last = layout.pages()[PAGES - 1].key();
    let moved: Layout = layout
        .move_item(
            &item,
            Place {
                container: Container::Page(last),
                index: 0,
            },
        )
        .expect("a move that changes two pages");

    validate(&layout, &cx).expect("the source validates");
    c.bench_function("validate/cold_15_pages_300_folders", |b| {
        b.iter(|| validate(black_box(&layout), black_box(&cx)));
    });
    let mut warm = Validator::new(cx);
    warm.validate(&layout).expect("warm up");
    c.bench_function("validate/cached_same_layout", |b| {
        b.iter(|| warm.validate(black_box(&layout)));
    });
    warm.validate(&moved).expect("the edit validates");
    c.bench_function("validate/cached_one_edit", |b| {
        b.iter(|| warm.validate(black_box(&moved)));
    });

    let v = validate(&layout, &cx).expect("validates");
    let mut ids = {
        let mut n = 0u64;
        move || {
            n += 1;
            PageUuid::parse(&format!("0000AAAA-0000-4000-8000-{n:012X}")).unwrap()
        }
    };
    let built = build_payload(&v, &inv, &mut ids).expect("builds");
    eprintln!(
        "payload: {} bytes, {} ignored",
        built.framed().len(),
        built.ignored().len()
    );
    c.bench_function("build_payload/15_pages_300_folders", |b| {
        b.iter(|| build_payload(black_box(&v), black_box(&inv), &mut ids));
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
