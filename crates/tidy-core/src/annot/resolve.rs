//! Looking marks up in a layout: where each one is now, what it covers, and which are orphans.

use std::collections::BTreeMap;

use crate::id::{FolderKey, ItemId, PageKey};
use crate::item::{DockTile, Folder, Tile};
use crate::layout::{Layout, Page};

use super::geom::GridPt;
use super::geom::{Geometry, GeometryError};
use super::{
    Anchor, Annotation, AnnotationKind, Annotations, Body, Layer, LayerId, MarkId, Stroke, Surface,
};

/// What a mark names that is no longer in the layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gone {
    /// An icon, folder or widget.
    Item,
    /// A page. Its key is not in the layout, or no page matches its stored signature.
    Page,
    /// A folder or a folder page. Its key or page is not in the layout, or no folder matches its
    /// stored signature.
    Folder,
    /// A cell, a point, a rectangle or a stroke that is not on the surface's grid.
    Outside,
    /// More than one page, folder or item matches the mark's target, so it names none of them.
    Ambiguous,
}

/// A mark whose target is gone. The mark is still in its layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Orphan {
    layer: LayerId,
    mark: MarkId,
    gone: Gone,
}

impl Orphan {
    pub fn layer(&self) -> LayerId {
        self.layer
    }

    pub fn mark(&self) -> MarkId {
        self.mark
    }

    /// What is gone. When an arrow loses both ends, the first one (`from`).
    pub fn gone(&self) -> Gone {
        self.gone
    }
}

/// A mark whose target is in the layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    layer: LayerId,
    mark: MarkId,
    at: Surface,
    covers: Option<Vec<ItemId>>,
}

impl Resolved {
    pub fn layer(&self) -> LayerId {
        self.layer
    }

    pub fn mark(&self) -> MarkId {
        self.mark
    }

    /// The surface the mark is on now. For an item it is where the item is now, so a mark follows
    /// an item that moved to another page. For an arrow it is the surface of its first end.
    pub fn at(&self) -> Surface {
        self.at
    }

    /// The items a region or a stroke covers, or the item an item mark names, in tile order. `None`
    /// when the surface has no geometry (a locked page), so the cover is not known. Empty for the
    /// kinds that cover nothing.
    pub fn covers(&self) -> Option<&[ItemId]> {
        self.covers.as_deref()
    }
}

/// Every mark, looked up in one layout.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Resolution {
    live: Vec<Resolved>,
    orphans: Vec<Orphan>,
}

impl Resolution {
    /// The marks whose target is in the layout, layer by layer, oldest first.
    pub fn live(&self) -> &[Resolved] {
        &self.live
    }

    /// The marks whose target is gone, in the same order.
    pub fn orphans(&self) -> &[Orphan] {
        &self.orphans
    }

    pub fn is_orphan(&self, mark: MarkId) -> bool {
        self.orphans.iter().any(|o| o.mark == mark)
    }

    pub fn get(&self, mark: MarkId) -> Option<&Resolved> {
        self.live.iter().find(|r| r.mark == mark)
    }
}

/// A folder, anywhere in the layout.
pub(super) fn find_folder(layout: &Layout, key: FolderKey) -> Option<&Folder> {
    let in_dock = layout.dock().iter().filter_map(|t| match t {
        DockTile::Folder(f) => Some(f),
        DockTile::Icon(_) => None,
    });
    let in_pages = layout
        .pages()
        .iter()
        .flat_map(|p| p.tiles())
        .filter_map(|t| match t {
            Tile::Folder(f) => Some(f),
            _ => None,
        });
    in_dock.chain(in_pages).find(|f| f.key() == key)
}

pub(super) fn find_page(layout: &Layout, key: PageKey) -> Option<&Page> {
    layout.pages().iter().find(|p| p.key() == key).map(|p| &**p)
}

impl Geometry {
    /// The geometry of a surface of `layout`. A page that is not in the layout, a folder that is
    /// not, or a folder with no page gives [`GeometryError::Missing`].
    pub fn of_surface(layout: &Layout, surface: Surface) -> Result<Self, GeometryError> {
        let grid = layout.grid();
        match surface {
            Surface::Dock => Self::of_dock(grid, layout.dock()),
            Surface::Page(key) => {
                Self::of_page(grid, find_page(layout, key).ok_or(GeometryError::Missing)?)
            }
            Surface::Folder { folder, page } => {
                let folder = find_folder(layout, folder).ok_or(GeometryError::Missing)?;
                let page = folder
                    .pages()
                    .get(usize::from(page))
                    .ok_or(GeometryError::Missing)?;
                Self::of_folder_page(grid, page)
            }
        }
    }
}

/// The columns and rows of a surface that is in the layout. Not tied to a lock: a locked page
/// has cells, though its tiles have no known rectangles.
pub(super) fn dims(layout: &Layout, surface: Surface) -> Option<(u8, u8)> {
    let grid = layout.grid();
    match surface {
        Surface::Dock => Some((grid.dock_slots, 1)),
        Surface::Page(key) => find_page(layout, key).map(|_| (grid.cols, grid.rows)),
        Surface::Folder { folder, page } => {
            let folder = find_folder(layout, folder)?;
            folder.pages().get(usize::from(page))?;
            super::geom::folder_dims(grid)
        }
    }
}

/// Every item of the layout and the surface it is on, in reading order: the dock, then the
/// pages; a folder, then its icons page by page.
pub(super) fn items(layout: &Layout) -> Vec<(ItemId, Surface)> {
    let mut out = Vec::new();
    for t in layout.dock() {
        out.push((t.id(), Surface::Dock));
        if let DockTile::Folder(f) = t {
            folder_items(&mut out, f);
        }
    }
    for p in layout.pages() {
        for t in p.tiles() {
            out.push((t.id(), Surface::Page(p.key())));
            if let Tile::Folder(f) = t {
                folder_items(&mut out, f);
            }
        }
    }
    out
}

fn folder_items(out: &mut Vec<(ItemId, Surface)>, f: &Folder) {
    for (n, page) in f.pages().iter().enumerate() {
        // A folder has at most `MAX_PLACES` pages, so the index fits.
        let on = Surface::Folder {
            folder: f.key(),
            page: u16::try_from(n).unwrap_or(u16::MAX),
        };
        out.extend(page.icons().map(|i| (i.id().clone(), on)));
    }
}

pub(super) fn gone_surface(s: Surface) -> Gone {
    match s {
        Surface::Page(_) | Surface::Dock => Gone::Page,
        Surface::Folder { .. } => Gone::Folder,
    }
}

struct Pass<'a> {
    layout: &'a Layout,
    items: BTreeMap<ItemId, Surface>,
    geoms: BTreeMap<Surface, Result<Geometry, GeometryError>>,
}

impl Pass<'_> {
    fn geometry(&mut self, s: Surface) -> &Result<Geometry, GeometryError> {
        let layout = self.layout;
        self.geoms
            .entry(s)
            .or_insert_with(|| Geometry::of_surface(layout, s))
    }

    /// The columns and rows of `s`, or what is gone.
    fn dims(&self, s: Surface) -> Result<(u8, u8), Gone> {
        dims(self.layout, s).ok_or_else(|| gone_surface(s))
    }

    /// `s` when it holds every point, else what is gone.
    fn holding(&self, s: Surface, points: &[GridPt]) -> Result<Surface, Gone> {
        let (cols, rows) = self.dims(s)?;
        let on = |p: &GridPt| p.x() <= f32::from(cols) && p.y() <= f32::from(rows);
        if points.iter().all(on) {
            Ok(s)
        } else {
            Err(Gone::Outside)
        }
    }

    /// The surface an anchor is on now, or what is gone.
    fn anchor(&self, a: &Anchor) -> Result<Surface, Gone> {
        match a {
            Anchor::Item(id) => self.items.get(id).copied().ok_or(Gone::Item),
            Anchor::Cell { on, cell } => {
                let (cols, rows) = self.dims(*on)?;
                if u16::from(cell.get()) < u16::from(cols) * u16::from(rows) {
                    Ok(*on)
                } else {
                    Err(Gone::Outside)
                }
            }
            Anchor::Point { on, at } => self.holding(*on, &[*at]),
        }
    }

    fn covers_of(
        &mut self,
        on: Surface,
        f: impl FnOnce(&Geometry) -> Vec<ItemId>,
    ) -> Option<Vec<ItemId>> {
        match self.geometry(on) {
            Ok(g) => Some(f(g)),
            Err(_) => None,
        }
    }

    fn kind(&mut self, kind: &AnnotationKind) -> Result<(Surface, Option<Vec<ItemId>>), Gone> {
        match kind {
            AnnotationKind::Item { item, .. } => {
                let at = self.items.get(item).copied().ok_or(Gone::Item)?;
                Ok((at, Some(vec![item.clone()])))
            }
            AnnotationKind::Whole { on, .. } => {
                self.dims(*on)?;
                Ok((*on, Some(Vec::new())))
            }
            AnnotationKind::Text { on, at, .. } => {
                self.holding(*on, &[*at])?;
                Ok((*on, Some(Vec::new())))
            }
            AnnotationKind::Region { on, rect, .. } => {
                let rect = *rect;
                let far = GridPt::new(rect.x() + rect.w(), rect.y() + rect.h())
                    .map_err(|_| Gone::Outside)?;
                self.holding(*on, &[far])?;
                Ok((*on, self.covers_of(*on, |g| g.in_rect(rect))))
            }
            AnnotationKind::Stroke(s) => self.stroke(s),
            AnnotationKind::Arrow { from, to, .. } => {
                let first = self.anchor(from)?;
                self.anchor(to)?;
                Ok((first, Some(Vec::new())))
            }
        }
    }

    fn stroke(&mut self, s: &Stroke) -> Result<(Surface, Option<Vec<ItemId>>), Gone> {
        let on = self.holding(s.on(), s.points())?;
        let covers = self.covers_of(on, |g| g.covered_by(s.points(), s.closed()));
        Ok((on, covers))
    }
}

pub(super) fn resolve(a: &Annotations, layout: &Layout) -> Resolution {
    let mut pass = Pass {
        layout,
        items: items(layout).into_iter().collect(),
        geoms: BTreeMap::new(),
    };
    let mut out = Resolution::default();
    for l in a.layers() {
        for m in l.marks() {
            out.push(&mut pass, l, m);
        }
    }
    out
}

impl Resolution {
    fn push(&mut self, pass: &mut Pass<'_>, l: &Layer, m: &Annotation) {
        let found = match &m.body {
            Body::Bound(kind) => pass.kind(kind),
            Body::Unbound(u) => Err(u.gone()),
        };
        match found {
            Ok((at, covers)) => self.live.push(Resolved {
                layer: l.id(),
                mark: m.id(),
                at,
                covers,
            }),
            Err(gone) => self.orphans.push(Orphan {
                layer: l.id(),
                mark: m.id(),
                gone,
            }),
        }
    }
}
