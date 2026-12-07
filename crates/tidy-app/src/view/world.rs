//! What is on the phone's screen right now, as plain data: every tile with its rectangle. The
//! element builder draws it, and the tests read it without a window.

use std::fmt;

use tidy_core::{DockTile, Folder, FolderKey, Icon, ItemId, Shape, Tile, Widget, WidgetBody};

pub use crate::aim::page_order;
use crate::aim::{self, Target};
use crate::art::IconArt;
use crate::geo::{self, Rect};
use crate::labels::{folder_label, icon_label, item_key, tile_label, widget_label};
use crate::state::Tidy;

/// How a tile looks. `Debug` shows the shape, never a name (G17).
#[derive(Clone, PartialEq)]
pub enum Body {
    Icon {
        art: IconArt,
        faded: bool,
    },
    /// Up to nine mini icons.
    Folder {
        minis: Vec<IconArt>,
    },
    Widget {
        art: IconArt,
        shape: Shape,
        stack: bool,
    },
    Suggestions,
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Body::Icon { art, faded } => f
                .debug_struct("Icon")
                .field("art", art)
                .field("faded", faded)
                .finish(),
            Body::Folder { minis } => f
                .debug_struct("Folder")
                .field("minis", &minis.len())
                .finish(),
            Body::Widget { shape, stack, .. } => f
                .debug_struct("Widget")
                .field("shape", shape)
                .field("stack", stack)
                .finish(),
            Body::Suggestions => f.write_str("Suggestions"),
        }
    }
}

/// Draw order: pages and dock, then an open folder, then the held icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Screen,
    Panel,
    Held,
}

/// One tile on the screen. `Debug` shows the label's length only (G17).
#[derive(Clone, PartialEq)]
pub struct Slot {
    pub layer: Layer,
    pub key: String,
    pub id: ItemId,
    pub rect: Rect,
    pub body: Body,
    pub label: String,
    /// Show the label under the icon.
    pub captioned: bool,
    /// Where a drag that starts here is measured from. `None`: not draggable now.
    pub grab: Option<Rect>,
    pub held: bool,
    /// The held icon would merge with this one.
    pub merge: bool,
}

#[derive(Clone, PartialEq)]
pub struct Panel {
    pub key: FolderKey,
    pub rect: Rect,
    pub title: String,
    /// The held icon left the panel: it fades so the page shows through.
    pub faded: bool,
}

#[derive(Clone, Default, PartialEq)]
pub struct World {
    pub slots: Vec<Slot>,
    /// Where the held icon would land, as an empty place.
    pub ghost: Option<Rect>,
    pub panel: Option<Panel>,
    /// Page dots on the screen: one per page.
    pub pages: usize,
    pub page: usize,
    /// Switcher dots, with the "+" dot when a page can be added.
    pub dots: usize,
    /// The switcher dot the held icon aims at.
    pub aimed_dot: Option<usize>,
}

fn art_for(tidy: &Tidy, id: &ItemId, label: &str) -> IconArt {
    tidy.art_of(id)
        .cloned()
        .unwrap_or_else(|| IconArt::new(&item_key(id), label))
}

fn icon_body(tidy: &Tidy, icon: &Icon) -> (Body, String) {
    let label = icon_label(tidy.names(), icon);
    let art = art_for(tidy, icon.id(), &label);
    let faded = matches!(icon.kind(), tidy_core::IconKind::Offloaded);
    (Body::Icon { art, faded }, label)
}

fn folder_body(tidy: &Tidy, folder: &Folder) -> (Body, String) {
    let minis = folder
        .icons()
        .take(9)
        .map(|i| {
            let label = icon_label(tidy.names(), i);
            art_for(tidy, i.id(), &label)
        })
        .collect();
    (Body::Folder { minis }, folder_label(folder))
}

fn widget_body(tidy: &Tidy, widget: &Widget) -> (Body, String) {
    let label = widget_label(tidy.names(), widget);
    let art = art_for(tidy, widget.id(), &label);
    let stack = matches!(widget.body(), WidgetBody::Stack { .. });
    (
        Body::Widget {
            art,
            shape: widget.size().shape(),
            stack,
        },
        label,
    )
}

fn tile_body(tidy: &Tidy, tile: &Tile) -> (Body, String) {
    match tile {
        Tile::Icon(i) => icon_body(tidy, i),
        Tile::Folder(f) => folder_body(tidy, f),
        Tile::Widget(w) => widget_body(tidy, w),
        Tile::Opaque(_) => (Body::Suggestions, tile_label(tidy.names(), tile)),
    }
}

/// The held item's body, from the draft.
fn held_body(tidy: &Tidy, id: &ItemId) -> Option<(Body, String)> {
    let layout = tidy.draft();
    for tile in layout.dock() {
        match tile {
            DockTile::Icon(i) if i.id() == id => return Some(icon_body(tidy, i)),
            DockTile::Folder(f) if &f.id() == id => return Some(folder_body(tidy, f)),
            DockTile::Folder(f) => {
                if let Some(i) = f.icons().find(|i| i.id() == id) {
                    return Some(icon_body(tidy, i));
                }
            }
            DockTile::Icon(_) => {}
        }
    }
    for page in layout.pages() {
        for tile in page.tiles() {
            if &tile.id() == id {
                return Some(tile_body(tidy, tile));
            }
            if let Tile::Folder(f) = tile
                && let Some(i) = f.icons().find(|i| i.id() == id)
            {
                return Some(icon_body(tidy, i));
            }
        }
    }
    None
}

fn dock_body(tidy: &Tidy, tile: &DockTile) -> (Body, String) {
    match tile {
        DockTile::Icon(i) => icon_body(tidy, i),
        DockTile::Folder(f) => folder_body(tidy, f),
    }
}

fn slot(key_id: &ItemId, rect: Rect, (body, label): (Body, String), captioned: bool) -> Slot {
    Slot {
        layer: Layer::Screen,
        key: format!("tile-{}", item_key(key_id)),
        id: key_id.clone(),
        rect,
        body,
        label,
        captioned,
        grab: None,
        held: false,
        merge: false,
    }
}

impl fmt::Debug for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Slot")
            .field("layer", &self.layer)
            .field("key", &format_args!("<{} bytes>", self.key.len()))
            .field("id", &self.id)
            .field("rect", &self.rect)
            .field("body", &self.body)
            .field("label", &format_args!("<{} bytes>", self.label.len()))
            .field("captioned", &self.captioned)
            .field("grab", &self.grab)
            .field("held", &self.held)
            .field("merge", &self.merge)
            .finish()
    }
}

impl fmt::Debug for Panel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Panel")
            .field("key", &self.key)
            .field("rect", &self.rect)
            .field("title", &format_args!("<{} bytes>", self.title.len()))
            .field("faded", &self.faded)
            .finish()
    }
}

impl fmt::Debug for World {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("World")
            .field("slots", &self.slots)
            .field("ghost", &self.ghost)
            .field("panel", &self.panel)
            .field("pages", &self.pages)
            .field("page", &self.page)
            .field("dots", &self.dots)
            .field("aimed_dot", &self.aimed_dot)
            .finish()
    }
}

/// Build the world from the editor's state.
#[must_use]
#[allow(clippy::too_many_lines)] // one pass over pages, dock, folder panel and the held icon
pub fn world(tidy: &Tidy) -> World {
    let layout = tidy.shown();
    let carry = tidy.carry();
    let held_id = carry.map(|c| c.item.clone());
    let mut w = World {
        pages: layout.pages().len(),
        page: tidy.page().min(layout.pages().len().saturating_sub(1)),
        ..World::default()
    };
    let can_new = layout.pages().len() < usize::from(layout.grid().page_cap());
    w.dots = w.pages + usize::from(can_new);
    let merge_onto = carry.and_then(|c| match &c.target {
        Some(Target::MakeFolder { onto }) => Some(onto.clone()),
        Some(Target::Folder { key, .. }) => Some(ItemId::Folder(*key)),
        _ => None,
    });
    if let Some(c) = carry {
        w.aimed_dot = match &c.target {
            Some(Target::Page { page, .. }) if geo::dot_at(c.pointer, w.dots).is_some() => {
                layout.pages().iter().position(|p| p.key() == *page)
            }
            Some(Target::NewPage { .. }) => Some(w.pages),
            _ => None,
        };
    }
    let panel_open = tidy
        .open_folder()
        .is_some_and(|k| tidy.shown_folder(k).is_some());

    let cols = layout.grid().cols;
    let last = layout.pages().len().saturating_sub(1);
    let first = w.page.saturating_sub(1);
    let pages = layout.pages();
    for pi in first..=(w.page + 1).min(last) {
        let Some(page) = pages.get(pi) else { continue };
        #[expect(clippy::cast_precision_loss, reason = "a page index is tiny")]
        let dx = (pi as f32 - w.page as f32) * geo::SCREEN_W;
        let cells = aim::anchors(layout, page.tiles(), page.pins());
        for (tile, cell) in page.tiles().iter().zip(cells) {
            let id = tile.id();
            let wide = tile.shape().is_some_and(|s| s != Shape::S1x1);
            let rect = if wide {
                geo::widget_rect(cell.get(), cols, tile.shape().unwrap_or(Shape::W2x2))
            } else {
                geo::tile_rect(cell.get(), cols)
            };
            let rect = rect.shifted(dx);
            if held_id.as_ref() == Some(&id) {
                if pi == w.page {
                    w.ghost = Some(if wide { rect } else { geo::icon_rect(rect) });
                }
                continue;
            }
            let mut s = slot(&id, rect, tile_body(tidy, tile), !wide);
            let draggable =
                pi == w.page && !panel_open && matches!(tile, Tile::Icon(_) | Tile::Folder(_));
            s.grab = draggable.then_some(rect);
            s.merge = merge_onto.as_ref() == Some(&id);
            w.slots.push(s);
        }
    }

    let slots = layout.grid().dock_slots;
    for (i, tile) in layout.dock().iter().enumerate() {
        let id = tile.id();
        let rect = geo::dock_tile_rect(i, slots);
        if held_id.as_ref() == Some(&id) {
            w.ghost = Some(geo::icon_rect(rect));
            continue;
        }
        let mut s = slot(&id, rect, dock_body(tidy, tile), false);
        s.grab = (!panel_open).then_some(rect);
        s.merge = merge_onto.as_ref() == Some(&id);
        w.slots.push(s);
    }

    if let Some(folder) = tidy.open_folder().and_then(|k| tidy.shown_folder(k)) {
        let count = tidy
            .folder(folder.key())
            .map_or(folder.icons().count(), |f| f.icons().count());
        let cols = geo::folder_cols(tidy.draft().grid());
        let rect = geo::panel_rect(count, cols);
        let faded = carry.is_some_and(|c| !rect.contains(c.pointer));
        w.panel = Some(Panel {
            key: folder.key(),
            rect,
            title: folder_label(folder),
            faded,
        });
        for (i, icon) in folder
            .pages()
            .first()
            .into_iter()
            .flat_map(|p| p.icons())
            .enumerate()
        {
            let tile = geo::panel_tile_rect(rect, i, cols);
            if held_id.as_ref() == Some(icon.id()) {
                w.ghost = Some(geo::icon_rect(tile));
                continue;
            }
            let mut s = slot(icon.id(), tile, icon_body(tidy, icon), true);
            s.layer = Layer::Panel;
            s.grab = Some(tile);
            w.slots.push(s);
        }
    }

    if let Some(c) = carry
        && let Some((body, label)) = held_body(tidy, &c.item)
    {
        let mut s = slot(
            &c.item,
            c.origin,
            (body, label),
            c.origin.h > geo::ICON + 1.0,
        );
        s.grab = Some(c.origin);
        s.layer = Layer::Held;
        s.held = true;
        w.slots.push(s);
    }
    w
}
