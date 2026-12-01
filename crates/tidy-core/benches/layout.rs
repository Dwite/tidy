//! Benches for PR 2 and PR 4: `place_page`, one edit, `diff` and `replay` on a 15-page layout
//! (O§12 rows 4 and 5), and `replay` of a draft whose moves conflict with the phone.
//!
//! No target numbers. Run `cargo bench -p tidy-core` to measure on the current machine.
//! States are synthetic and come from `tests/common/synth.rs`.

#[path = "../tests/common/synth.rs"]
mod synth;

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use synth::{Shape, state};
use tidy_core::{
    Cell, Container, Grid, ItemId, Layout, Pins, Place, Tile, diff, place_page, replay,
};

/// 15 pages of 20 folders with 3 icons each: 300 folders, and 4 free cells on every page.
fn folder_pages() -> Layout {
    let pages: Vec<Vec<Shape>> = (0..15)
        .map(|_| (0..20).map(|_| Shape::Folder(vec![3])).collect())
        .collect();
    let layout = state(&[], &pages).layout().clone();
    assert!(layout.read_only().is_none());
    layout
}

/// The first icon of folder `f` on page `p`.
fn folder_icon(l: &Layout, p: usize, f: usize) -> ItemId {
    match &l.pages()[p].tiles()[f] {
        Tile::Folder(folder) => folder.icons().next().expect("a folder icon").id().clone(),
        other => panic!("expected a folder, got {other:?}"),
    }
}

/// A draft that renames every folder and moves `n` folder icons onto the free cells of the
/// first pages, and a phone on which other folder icons took those cells first. Those pages
/// conflict, and so do the folders on them: the merge keeps only the renames on the other pages.
fn blocked(base: &Layout, n: usize) -> (Layout, Layout) {
    let (mut draft, mut phone) = (base.clone(), base.clone());
    for p in base.pages() {
        for t in p.tiles() {
            if let Tile::Folder(f) = t {
                draft = draft
                    .rename_folder(f.key(), "Renamed")
                    .expect("the rename applies");
            }
        }
    }
    for p in 0..n.div_ceil(4) {
        let page = Container::Page(base.pages()[p].key());
        for i in 0..4 {
            let to = Place {
                container: page,
                index: 20 + i,
            };
            phone = phone
                .move_item(&folder_icon(base, p, 4 + i), to)
                .expect("the phone move fits");
            if p * 4 + i < n {
                draft = draft
                    .move_item(&folder_icon(base, p, i), to)
                    .expect("the draft move fits");
            }
        }
    }
    (draft, phone)
}

/// A page with pins and mixed widgets: the worst case for first-fit. 18 of 24 cells.
fn mixed_page() -> (Vec<Tile>, Pins) {
    let page = vec![
        Shape::App,
        Shape::Widget("medium"),
        Shape::App,
        Shape::Widget("small"),
        Shape::App,
        Shape::App,
        Shape::App,
        Shape::App,
    ];
    let session = state(&[], &[page]);
    let layout = session.layout();
    let tiles = layout.pages()[0].tiles().to_vec();
    // Pin three apps so that placement has to route around them: the medium widget cannot
    // take row 0, and the small one cannot take columns 1 and 2 of rows 0 and 1.
    let pins: Vec<(ItemId, Cell)> = [(0, 1), (2, 2), (5, 22)]
        .iter()
        .map(|&(i, c)| (tiles[i].id(), Cell::new(c).unwrap()))
        .collect();
    (tiles, Pins::new(pins))
}

/// 15 editable pages. A page with a medium widget holds 12 apps, so every page fits.
fn fifteen_pages() -> Layout {
    let pages: Vec<Vec<Shape>> = (0..15)
        .map(|p| {
            let apps = if p % 3 == 0 { 12 } else { 20 };
            let mut v: Vec<Shape> = (0..apps).map(|_| Shape::App).collect();
            if p % 3 == 0 {
                v.push(Shape::Widget("medium"));
            }
            if p % 4 == 0 {
                v.push(Shape::Folder(vec![5, 3]));
            }
            v
        })
        .collect();
    let layout = state(&[Shape::App, Shape::App, Shape::App], &pages)
        .layout()
        .clone();
    assert_eq!(layout.pages().len(), 15);
    assert!(layout.read_only().is_none());
    assert!(layout.pages().iter().all(|p| p.lock().is_none()));
    layout
}

fn bench(c: &mut Criterion) {
    let grid = Grid::default();
    let (tiles, pins) = mixed_page();
    place_page(&grid, &tiles, &pins).expect("the mixed page places");
    c.bench_function("place_page/mixed_widgets_and_pins", |b| {
        b.iter(|| place_page(black_box(&grid), black_box(&tiles), black_box(&pins)));
    });
    let full: Vec<Tile> = state(&[], &[(0..24).map(|_| Shape::App).collect()])
        .layout()
        .pages()[0]
        .tiles()
        .to_vec();
    place_page(&grid, &full, &Pins::default()).expect("24 icons place");
    c.bench_function("place_page/24_icons", |b| {
        b.iter(|| {
            place_page(
                black_box(&grid),
                black_box(&full),
                black_box(&Pins::default()),
            )
        });
    });

    let layout = fifteen_pages();
    let item = layout.pages()[0].tiles()[0].id();
    let to = Place {
        container: Container::Page(layout.pages()[14].key()),
        index: 0,
    };
    layout.move_item(&item, to).expect("the move succeeds");
    c.bench_function("edit/move_between_pages_15_pages", |b| {
        b.iter(|| black_box(&layout).move_item(black_box(&item), black_box(to)));
    });
    let to_dock = Place {
        container: Container::Dock,
        index: 0,
    };
    let in_page = layout.pages()[7].tiles()[3].id();
    layout
        .move_item(&in_page, to_dock)
        .expect("the move to the dock succeeds");
    c.bench_function("edit/move_to_dock_15_pages", |b| {
        b.iter(|| black_box(&layout).move_item(black_box(&in_page), black_box(to_dock)));
    });
    let pinned = layout.pages()[2].tiles()[0].id();
    let cell = Cell::new(23).unwrap();
    layout.pin(&pinned, cell).expect("the pin succeeds");
    c.bench_function("edit/pin_15_pages", |b| {
        let id = &pinned;
        b.iter(|| black_box(&layout).pin(black_box(id), black_box(cell)));
    });
}

/// `base` after `n` moves between pages, picked by a fixed pseudo-random sequence. A move that
/// the layout refuses (a full page) is skipped.
fn edited(base: &Layout, n: usize) -> Layout {
    let ids: Vec<ItemId> = base
        .pages()
        .iter()
        .flat_map(|p| p.tiles().iter().map(Tile::id))
        .collect();
    let mut l = base.clone();
    let (mut x, mut done, mut tries) = (0x9e37_79b9_7f4a_7c15_u64, 0, 0);
    while done < n && tries < n * 100 {
        tries += 1;
        x = x
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let item = &ids[usize::try_from(x >> 33).unwrap() % ids.len()];
        let page = usize::try_from(x >> 20).unwrap() % l.pages().len();
        let to = Place {
            container: Container::Page(l.pages()[page].key()),
            index: usize::try_from((x >> 8) % 4).unwrap(),
        };
        if let Ok(next) = l.move_item(item, to) {
            l = next;
            done += 1;
        }
    }
    l
}

fn bench_diff(c: &mut Criterion) {
    let base = fifteen_pages();
    // The phone moved one app within the last page.
    let last = Container::Page(base.pages()[14].key());
    let moved = base.pages()[14].tiles()[3].id();
    let phone = base
        .move_item(
            &moved,
            Place {
                container: last,
                index: 0,
            },
        )
        .expect("the phone move fits");
    for n in [1, 10, 100] {
        let after = edited(&base, n);
        c.bench_function(&format!("diff/{n}_edits_15_pages"), |b| {
            b.iter(|| diff(black_box(&base), black_box(&after)));
        });
        let r = replay(&base, &after, &base).expect("the base is editable");
        assert_eq!(r.conflicts.len(), 0);
        assert_eq!(r.layout, after);
        replay(&base, &after, &phone).expect("the phone is editable");
        c.bench_function(&format!("replay/{n}_edits_15_pages"), |b| {
            b.iter(|| replay(black_box(&base), black_box(&after), black_box(&phone)));
        });
    }
}

fn bench_blocked(c: &mut Criterion) {
    let base = folder_pages();
    for n in [15, 30, 60] {
        let (draft, phone) = blocked(&base, n);
        let r = replay(&base, &draft, &phone).expect("the phone is editable");
        // Each blocked page loses its 20 renames, and every move is lost.
        let blocked_pages = n.div_ceil(4);
        assert_eq!(r.conflicts.len(), n + 20 * blocked_pages);
        assert!(diff(&base, &draft).len() >= r.conflicts.len());
        assert_eq!(
            r.layout.pages()[..blocked_pages],
            phone.pages()[..blocked_pages]
        );
        assert_eq!(
            r.layout.pages()[blocked_pages..],
            draft.pages()[blocked_pages..]
        );
        c.bench_function(&format!("replay/{n}_conflicting_moves_300_folders"), |b| {
            b.iter(|| replay(black_box(&base), black_box(&draft), black_box(&phone)));
        });
    }
}

criterion_group!(benches, bench, bench_diff, bench_blocked);
criterion_main!(benches);
