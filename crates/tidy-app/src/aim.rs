//! Where a held icon would land: the drop target under the pointer, the layout that shows it,
//! and why a target is refused.
//!
//! Pure. Input is the draft layout, what is open and a pointer in screen points
//! ([`crate::geo`]); output is a [`Target`] and the layout after that move. A drag runs this when
//! the pointer crosses into another cell, not on every frame.

use tidy_core::{
    Cell, Container, DockTile, EditError, Folder, FolderKey, ItemId, Layout, LayoutError, PageKey,
    Pins, Place, Session, Shape, Tile, place_page,
};

use crate::geo::{self, Rect};

/// What dropping here does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Insert into a page at `index` among the tiles that stay.
    Page {
        page: PageKey,
        index: usize,
    },
    Dock {
        index: usize,
    },
    /// Into a folder's page. `page` equal to the folder's page count starts a new page.
    Folder {
        key: FolderKey,
        page: usize,
        index: usize,
    },
    /// Make a folder of the held icon and `onto`.
    MakeFolder {
        onto: ItemId,
    },
    /// A page of its own at page position `index`.
    NewPage {
        index: usize,
    },
}

/// Why a spot refuses the icon. Fixed words: they are shown to the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    WidgetPage,
    WidgetNeedsPage,
    DockFull,
    PageFull,
    FolderFull,
    NoNestedFolder,
    Other,
}

impl Refusal {
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            Refusal::WidgetPage => "This page holds a widget. Widgets keep a page to themselves.",
            Refusal::WidgetNeedsPage => "A widget needs a page of its own.",
            Refusal::DockFull => "The dock is full.",
            Refusal::PageFull => "That page is full.",
            Refusal::FolderFull => "That folder is full.",
            Refusal::NoNestedFolder => "A folder cannot go inside a folder.",
            Refusal::Other => "That move is not allowed.",
        }
    }
}

/// The result of aiming: a target and its preview, or the reason there is none.
#[derive(Clone, Debug, PartialEq)]
pub struct Aim {
    pub target: Option<Target>,
    /// The layout after the move, for a target that reorders. `None` for a merge or a new page,
    /// and when there is no target.
    pub preview: Option<Layout>,
    pub refusal: Option<Refusal>,
}

impl Aim {
    fn none(refusal: Option<Refusal>) -> Self {
        Self {
            target: None,
            preview: None,
            refusal,
        }
    }
}

/// What the aim looks at besides the pointer.
pub struct Scene<'a> {
    pub layout: &'a Layout,
    /// The page on screen.
    pub page: usize,
    pub open_folder: Option<FolderKey>,
}

/// What [`Spot`] needs from the scene. Taken when an icon lifts, and again when the page turns
/// or a wait arms a merge: never per frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    page: usize,
    dots: usize,
    /// The open folder's panel, how many of its icons stay, and its columns.
    panel: Option<(Rect, usize, u8)>,
    dock_slots: u8,
    cols: u8,
    rows: u8,
}

impl Frame {
    #[must_use]
    pub fn of(scene: &Scene, item: &ItemId) -> Self {
        let layout = scene.layout;
        let pages = layout.pages().len();
        let can_new_page = pages < usize::from(layout.grid().page_cap());
        let panel = scene
            .open_folder
            .and_then(|k| find_folder(layout, k))
            .map(|f| {
                let cols = geo::folder_cols(layout.grid());
                (
                    geo::panel_rect(f.icons().count(), cols),
                    f.icons().filter(|i| i.id() != item).count(),
                    cols,
                )
            });
        Self {
            page: scene.page,
            dots: pages + usize::from(can_new_page),
            panel,
            dock_slots: layout.grid().dock_slots,
            cols: layout.grid().cols,
            rows: layout.grid().rows,
        }
    }
}

/// The pointer in the terms [`aim`] and the merge and edge waits can change on, found by
/// arithmetic. A drag aims again only when its spot changes (O§12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spot {
    page: usize,
    dot: Option<usize>,
    panel: Option<usize>,
    dock: Option<usize>,
    /// The page cell the aim takes, with the pointer above the grid on the top row.
    cell: Option<u8>,
    /// Over the part of an icon that merges.
    on_icon: bool,
    /// In the strip at the left (-1) or right (1) edge of the screen.
    edge: i8,
}

/// The spot of the pointer `p` in `frame`.
#[must_use]
pub fn spot(frame: &Frame, p: [f32; 2]) -> Spot {
    let on_screen = p[1] < geo::DOCK_Y && (0.0..geo::SCREEN_W).contains(&p[0]);
    let cell = on_screen
        .then(|| geo::cell_at([p[0], p[1].max(geo::GRID_Y)], frame.cols, frame.rows))
        .flatten();
    let on_icon = on_screen
        && geo::cell_at(p, frame.cols, frame.rows).is_some_and(|c| {
            geo::icon_rect(geo::tile_rect(c, frame.cols))
                .inset(geo::ICON * 0.2)
                .contains(p)
        });
    let edge = match p {
        [x, y] if (0.0..geo::DOCK_Y).contains(&y) && x < geo::EDGE => -1,
        [x, y] if (0.0..geo::DOCK_Y).contains(&y) && x > geo::SCREEN_W - geo::EDGE => 1,
        _ => 0,
    };
    Spot {
        page: frame.page,
        dot: geo::dot_at(p, frame.dots),
        panel: frame
            .panel
            .filter(|(r, ..)| r.contains(p))
            .map(|(r, n, cols)| geo::panel_slot_at(r, p, n, cols)),
        dock: geo::dock_rect()
            .inset(-geo::p_dock_slop())
            .contains(p)
            .then(|| geo::dock_slot_at(p[0], frame.dock_slots)),
        cell,
        on_icon,
        edge,
    }
}

/// The anchor cell of each tile of a page, in tile order. A page that does not place keeps the
/// reading order.
#[must_use]
pub fn anchors(layout: &Layout, tiles: &[Tile], pins: &Pins) -> Vec<Cell> {
    place_page(layout.grid(), tiles, pins).unwrap_or_else(|_| {
        (0u8..)
            .take(tiles.len())
            .map(|n| Cell::new(n.min(31)).unwrap_or_else(|| Cell::new(0).expect("cell 0")))
            .collect()
    })
}

fn is_wide(tile: &Tile) -> bool {
    tile.shape() != Some(Shape::S1x1)
}

fn find_folder(layout: &Layout, key: FolderKey) -> Option<&Folder> {
    layout
        .dock()
        .iter()
        .filter_map(|t| match t {
            DockTile::Folder(f) => Some(f),
            DockTile::Icon(_) => None,
        })
        .chain(layout.pages().iter().flat_map(|p| {
            p.tiles().iter().filter_map(|t| match t {
                Tile::Folder(f) => Some(f),
                _ => None,
            })
        }))
        .find(|f| f.key() == key)
}

fn tile_of(layout: &Layout, item: &ItemId) -> Option<Tile> {
    layout
        .pages()
        .iter()
        .flat_map(|p| p.tiles())
        .find(|t| &t.id() == item)
        .cloned()
}

/// The page that holds `item` as a tile, if any.
fn source_page(layout: &Layout, item: &ItemId) -> Option<usize> {
    layout
        .pages()
        .iter()
        .position(|p| p.tiles().iter().any(|t| &t.id() == item))
}

/// The tiles of a page without `item`, with the pins that remain.
fn without(layout: &Layout, page: usize, item: &ItemId) -> (Vec<Tile>, Pins) {
    let p = &layout.pages()[page];
    let tiles = p
        .tiles()
        .iter()
        .filter(|t| &t.id() != item)
        .cloned()
        .collect();
    let pins = Pins::new(
        p.pins()
            .iter()
            .filter(|(id, _)| id != item)
            .cloned()
            .collect(),
    );
    (tiles, pins)
}

/// The tile whose icon the pointer is over, when the held icon could merge with it.
#[must_use]
pub fn merge_candidate(scene: &Scene, item: &ItemId, p: [f32; 2]) -> Option<ItemId> {
    let layout = scene.layout;
    if scene.page >= layout.pages().len() || !matches!(tile_of_any(layout, item)?, Held::Icon) {
        return None;
    }
    let (tiles, pins) = without(layout, scene.page, item);
    let cells = anchors(layout, &tiles, &pins);
    let cols = layout.grid().cols;
    tiles.iter().zip(cells).find_map(|(tile, cell)| {
        let mergeable = matches!(tile, Tile::Icon(_) | Tile::Folder(_));
        let zone = geo::icon_rect(geo::tile_rect(cell.get(), cols)).inset(geo::ICON * 0.2);
        (mergeable && zone.contains(p)).then(|| tile.id())
    })
}

enum Held {
    Icon,
    Folder,
    Wide,
}

fn tile_of_any(layout: &Layout, item: &ItemId) -> Option<Held> {
    if let Some(tile) = tile_of(layout, item) {
        return Some(match &tile {
            Tile::Icon(_) => Held::Icon,
            _ if is_wide(&tile) => Held::Wide,
            _ => Held::Folder,
        });
    }
    let folders = layout
        .dock()
        .iter()
        .filter_map(|t| match t {
            DockTile::Folder(f) => Some(f),
            DockTile::Icon(_) => None,
        })
        .chain(layout.pages().iter().flat_map(|p| {
            p.tiles().iter().filter_map(|t| match t {
                Tile::Folder(f) => Some(f),
                _ => None,
            })
        }));
    let in_dock = layout.dock().iter().any(|t| match t {
        DockTile::Icon(i) => i.id() == item,
        DockTile::Folder(f) => &f.id() == item,
    });
    if in_dock {
        return Some(if matches!(item, ItemId::Folder(_)) {
            Held::Folder
        } else {
            Held::Icon
        });
    }
    let mut folders = folders;
    folders
        .find(|f| f.icons().any(|i| i.id() == item))
        .map(|_| Held::Icon)
}

fn refusal_of(error: &EditError) -> Refusal {
    match error {
        EditError::Invalid(LayoutError::DockOverCapacity { .. }) => Refusal::DockFull,
        EditError::Invalid(LayoutError::PageDoesNotFit { .. }) => Refusal::PageFull,
        EditError::Invalid(LayoutError::FolderPageOverCapacity { .. }) => Refusal::FolderFull,
        EditError::CannotHold { .. } => Refusal::NoNestedFolder,
        _ => Refusal::Other,
    }
}

/// A page that holds a widget takes nothing, and a widget takes a page of its own: validation
/// refuses a write that mixes them, so the editor refuses the drop.
fn page_rule(layout: &Layout, page: usize, item: &ItemId) -> Result<(), Refusal> {
    let (tiles, _) = without(layout, page, item);
    if tiles.iter().any(is_wide) {
        return Err(Refusal::WidgetPage);
    }
    if tile_of(layout, item).is_some_and(|t| is_wide(&t)) && !tiles.is_empty() {
        return Err(Refusal::WidgetNeedsPage);
    }
    Ok(())
}

/// The layout after moving `item` to `target`, for a target that reorders.
pub fn preview(layout: &Layout, item: &ItemId, target: &Target) -> Result<Option<Layout>, Refusal> {
    let place = match target {
        Target::Page { page, index } => {
            let at = layout
                .pages()
                .iter()
                .position(|p| p.key() == *page)
                .ok_or(Refusal::Other)?;
            page_rule(layout, at, item)?;
            Place {
                container: Container::Page(*page),
                index: *index,
            }
        }
        Target::Dock { index } => Place {
            container: Container::Dock,
            index: *index,
        },
        Target::Folder { key, page, index } => Place {
            container: Container::Folder {
                key: *key,
                page: *page,
            },
            index: *index,
        },
        Target::MakeFolder { .. } | Target::NewPage { .. } => return Ok(None),
    };
    layout
        .move_item(item, place)
        .map(Some)
        .map_err(|e| refusal_of(&e))
}

fn done(layout: &Layout, item: &ItemId, target: Target) -> Aim {
    match preview(layout, item, &target) {
        Ok(preview) => Aim {
            target: Some(target),
            preview,
            refusal: None,
        },
        Err(refusal) => Aim::none(Some(refusal)),
    }
}

/// The switcher dot under the pointer, as a drop on that page or on a new one.
fn aim_switcher(layout: &Layout, item: &ItemId, p: [f32; 2], can_new_page: bool) -> Option<Aim> {
    let pages = layout.pages();
    let dots = pages.len() + usize::from(can_new_page);
    let i = geo::dot_at(p, dots)?;
    if i < pages.len() {
        let (tiles, _) = without(layout, i, item);
        return Some(done(
            layout,
            item,
            Target::Page {
                page: pages[i].key(),
                index: tiles.len(),
            },
        ));
    }
    let emptied = source_page(layout, item).is_some_and(|s| pages[s].tiles().len() == 1);
    Some(done(
        layout,
        item,
        Target::NewPage {
            index: pages.len() - usize::from(emptied),
        },
    ))
}

/// Aim the held `item` at the pointer `p`. `armed` names the tile the pointer has rested on long
/// enough to merge with.
#[must_use]
pub fn aim(scene: &Scene, item: &ItemId, p: [f32; 2], armed: Option<&ItemId>) -> Aim {
    let layout = scene.layout;
    let pages = layout.pages();
    let held = tile_of_any(layout, item);
    let can_new_page = pages.len() < usize::from(layout.grid().page_cap());

    if let Some(found) = aim_switcher(layout, item, p, can_new_page) {
        return found;
    }

    if let Some(folder) = scene.open_folder.and_then(|k| find_folder(layout, k)) {
        let cols = geo::folder_cols(layout.grid());
        let panel = geo::panel_rect(folder.icons().count(), cols);
        if panel.contains(p) {
            let others = folder.icons().filter(|i| i.id() != item).count();
            return done(
                layout,
                item,
                Target::Folder {
                    key: folder.key(),
                    page: 0,
                    index: geo::panel_slot_at(panel, p, others, cols),
                },
            );
        }
    }

    if geo::dock_rect().inset(-geo::p_dock_slop()).contains(p) {
        let others = layout.dock().iter().filter(|t| &t.id() != item).count();
        let slots = layout.grid().dock_slots;
        return done(
            layout,
            item,
            Target::Dock {
                index: geo::dock_slot_at(p[0], slots).min(others),
            },
        );
    }

    if scene.page >= pages.len() || p[1] >= geo::DOCK_Y || !(0.0..geo::SCREEN_W).contains(&p[0]) {
        return Aim::none(None);
    }
    let page = &pages[scene.page];
    if let Some(onto) = armed.filter(|_| matches!(held, Some(Held::Icon))) {
        if let Some(Tile::Folder(f)) = tile_of(layout, onto) {
            let slots = usize::from(layout.grid().folder_page_slots);
            let last = f.pages().len().saturating_sub(1);
            let (page_no, index) = if f.pages().get(last).is_some_and(|pg| pg.len() < slots) {
                (last, f.pages()[last].len())
            } else {
                (f.pages().len(), 0)
            };
            return done(
                layout,
                item,
                Target::Folder {
                    key: f.key(),
                    page: page_no,
                    index,
                },
            );
        }
        return Aim {
            target: Some(Target::MakeFolder { onto: onto.clone() }),
            preview: None,
            refusal: None,
        };
    }
    let (tiles, pins) = without(layout, scene.page, item);
    let cells = anchors(layout, &tiles, &pins);
    let cols = layout.grid().cols;
    let rows = layout.grid().rows;
    let under = geo::cell_at([p[0], p[1].max(geo::GRID_Y)], cols, rows);
    let index = match under {
        Some(c) => cells
            .iter()
            .position(|a| a.get() >= c)
            .unwrap_or(tiles.len()),
        None => tiles.len(),
    };
    done(
        layout,
        item,
        Target::Page {
            page: page.key(),
            index,
        },
    )
}

/// Make the move `target` asks for, as one undo step.
pub fn commit(session: &mut Session, item: &ItemId, target: &Target) -> Result<(), Refusal> {
    let result = match target {
        Target::Page { page, index } => session.move_item(
            item,
            Place {
                container: Container::Page(*page),
                index: *index,
            },
        ),
        Target::Dock { index } => session.move_item(
            item,
            Place {
                container: Container::Dock,
                index: *index,
            },
        ),
        Target::Folder { key, page, index } => session.move_item(
            item,
            Place {
                container: Container::Folder {
                    key: *key,
                    page: *page,
                },
                index: *index,
            },
        ),
        Target::MakeFolder { onto } => session.create_folder(item, onto, "New Folder"),
        Target::NewPage { index } => session.move_to_new_page(item, *index),
    };
    result.map(|_| ()).map_err(|e| refusal_of(&e))
}

/// The tile box the held `item` occupies in `layout` on screen, for the drop slot: `None` when
/// it is on no visible page.
#[must_use]
pub fn slot_of(layout: &Layout, page: usize, item: &ItemId) -> Option<Rect> {
    let p = layout.pages().get(page)?;
    let cells = anchors(layout, p.tiles(), p.pins());
    p.tiles()
        .iter()
        .zip(cells)
        .find(|(t, _)| &t.id() == item)
        .map(|(_, c)| geo::tile_rect(c.get(), layout.grid().cols))
}

/// The items of a page in reading order.
#[must_use]
pub fn page_order(layout: &Layout, page: usize) -> Vec<ItemId> {
    layout
        .pages()
        .get(page)
        .map(|p| {
            let cells = anchors(layout, p.tiles(), p.pins());
            let mut ordered: Vec<_> = p.tiles().iter().map(Tile::id).zip(cells).collect();
            ordered.sort_by_key(|(_, c)| c.get());
            ordered.into_iter().map(|(id, _)| id).collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::demo::DemoPhone;
    use crate::engine::{Backend, load_blocking};

    fn demo() -> Layout {
        let loaded = load_blocking(&Backend::Demo(Arc::new(DemoPhone::new()))).expect("loads");
        loaded.session.layout().clone()
    }

    fn first_icon(layout: &Layout, page: usize) -> ItemId {
        layout.pages()[page]
            .tiles()
            .iter()
            .find_map(|t| match t {
                Tile::Icon(i) => Some(i.id().clone()),
                _ => None,
            })
            .expect("an icon")
    }

    fn cell_center(cell: u8) -> [f32; 2] {
        geo::icon_rect(geo::tile_rect(cell, geo::COLS)).center()
    }

    fn scene(layout: &Layout, page: usize) -> Scene<'_> {
        Scene {
            layout,
            page,
            open_folder: None,
        }
    }

    #[test]
    fn the_cell_under_the_pointer_is_the_insertion_index() {
        let layout = demo();
        let item = first_icon(&layout, 0);
        let aimed = aim(&scene(&layout, 0), &item, cell_center(5), None);
        let Some(Target::Page { index, .. }) = aimed.target else {
            panic!("a page target: {aimed:?}");
        };
        assert_eq!(index, 5);
        let preview = aimed.preview.expect("a preview");
        let order = page_order(&preview, 0);
        assert_eq!(order[5], item, "the held icon lands in the aimed cell");
    }

    #[test]
    fn a_page_with_a_widget_refuses_icons() {
        let layout = demo();
        let item = first_icon(&layout, 0);
        let widget_page = layout.pages()[1].key();
        let target = Target::Page {
            page: widget_page,
            index: 0,
        };
        assert_eq!(preview(&layout, &item, &target), Err(Refusal::WidgetPage));
    }

    #[test]
    fn a_full_dock_refuses_a_fifth_icon() {
        let layout = demo();
        let item = first_icon(&layout, 0);
        assert_eq!(
            preview(&layout, &item, &Target::Dock { index: 0 }),
            Err(Refusal::DockFull)
        );
    }

    #[test]
    fn resting_over_an_icon_arms_a_merge_only_when_asked() {
        let layout = demo();
        let item = first_icon(&layout, 0);
        let s = scene(&layout, 0);
        let onto = merge_candidate(&s, &item, cell_center(1)).expect("an icon under the pointer");
        let quick = aim(&s, &item, cell_center(1), None);
        assert!(matches!(quick.target, Some(Target::Page { .. })));
        let rested = aim(&s, &item, cell_center(1), Some(&onto));
        assert_eq!(rested.target, Some(Target::MakeFolder { onto }));
        assert!(rested.preview.is_none());
    }

    #[test]
    fn a_folder_cannot_hold_a_folder() {
        let layout = demo();
        let folder = layout.pages()[0]
            .tiles()
            .iter()
            .find_map(|t| match t {
                Tile::Folder(f) => Some(f.clone()),
                _ => None,
            })
            .expect("a folder on page 1");
        let other = layout.pages()[2]
            .tiles()
            .iter()
            .find_map(|t| match t {
                Tile::Folder(f) => Some(f.key()),
                _ => None,
            })
            .expect("a folder on page 3");
        let target = Target::Folder {
            key: other,
            page: 0,
            index: 0,
        };
        assert_eq!(
            preview(&layout, &folder.id(), &target),
            Err(Refusal::NoNestedFolder)
        );
    }

    #[test]
    fn the_plus_dot_aims_at_a_new_page_and_a_dot_at_the_end_of_its_page() {
        let layout = demo();
        let item = first_icon(&layout, 0);
        let dots = layout.pages().len() + 1;
        let plus = geo::dot_center(layout.pages().len(), dots);
        let at = |p| aim(&scene(&layout, 0), &item, p, None).target;
        assert_eq!(at(plus), Some(Target::NewPage { index: 4 }));
        let third = geo::dot_center(2, dots);
        let Some(Target::Page { page, index }) = at(third) else {
            panic!("a page target");
        };
        assert_eq!(page, layout.pages()[2].key());
        assert_eq!(index, layout.pages()[2].tiles().len());
    }
}
