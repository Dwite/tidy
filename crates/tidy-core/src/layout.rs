//! Pages, grid and the decoded layout (O§2.3).
//!
//! PR 1 only builds a `Layout` from a decode. Placement, `Layout::new` limit checks and edit
//! ops come in PR 2.

use std::sync::Arc;

use crate::id::{Cell, ItemId, PageKey};
use crate::item::{DockTile, Tile};
use crate::raw::RawDict;

/// Where the grid numbers came from.
#[derive(Clone, Debug, PartialEq)]
pub enum GridSource {
    /// Spec §4 defaults. The phone's metrics were not read.
    Defaults,
    /// `getHomeScreenIconMetrics` reply (spec §1.3).
    Metrics(RawDict),
    /// Some numbers from metrics, the rest from defaults.
    Mixed,
}

/// Grid limits of one phone. Plain data in PR 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub cols: u8,
    pub rows: u8,
    pub dock_slots: u8,
    /// Icons per folder page. Unverified, OQ10.
    pub folder_page_slots: u8,
    pub max_pages: u8,
    pub source: GridSource,
}

impl Default for Grid {
    /// iPhone defaults: 4 x 6, dock 4, folder page 9, 15 pages (spec §4).
    fn default() -> Self {
        Self {
            cols: 4,
            rows: 6,
            dock_slots: 4,
            folder_page_slots: 9,
            max_pages: 15,
            source: GridSource::Defaults,
        }
    }
}

impl Grid {
    /// Cells on one page.
    pub fn cells(&self) -> u16 {
        u16::from(self.cols) * u16::from(self.rows)
    }
}

/// Why a page is shown but not editable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageLock {
    /// A widget-like item on the page has a footprint we cannot size (P37).
    UnknownFootprint(ItemId),
    /// The page breaks our model: it holds an item the types cannot hold, or it exceeds the grid.
    DoesNotFitModel,
}

/// Pinned cells (spec §6). Never filled from a read (P18).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pins(Vec<(ItemId, Cell)>);

impl Pins {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &(ItemId, Cell)> {
        self.0.iter()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    pub(crate) key: PageKey,
    pub(crate) tiles: Vec<Tile>,
    pub(crate) pins: Pins,
    pub(crate) lock: Option<PageLock>,
}

impl Page {
    pub fn key(&self) -> PageKey {
        self.key
    }

    pub fn tiles(&self) -> &[Tile] {
        &self.tiles
    }

    pub fn pins(&self) -> &Pins {
        &self.pins
    }

    /// `Some` when the page is shown but not editable. A locked page must equal its source in
    /// any write.
    pub fn lock(&self) -> Option<&PageLock> {
        self.lock.as_ref()
    }
}

/// Why the whole layout is view-only. Validation refuses every write while this is set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadOnly {
    /// The reply's top-level shape or a top-level key is not recognized (G3).
    UnknownTopLevel,
    /// The device dock or page count is over the grid limits.
    GridMismatch,
    /// The dock holds an item the dock types cannot hold, such as a widget.
    DockDoesNotFitModel,
}

/// The decoded Home Screen. Fields are private.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    grid: Arc<Grid>,
    dock: Arc<Vec<DockTile>>,
    pages: Vec<Arc<Page>>,
    read_only: Option<ReadOnly>,
}

impl Layout {
    /// Decode output. Limits are not enforced: device reality outranks our model of it.
    pub(crate) fn from_decoded(
        grid: Arc<Grid>,
        dock: Arc<Vec<DockTile>>,
        pages: Vec<Arc<Page>>,
        read_only: Option<ReadOnly>,
    ) -> Self {
        Self {
            grid,
            dock,
            pages,
            read_only,
        }
    }

    pub fn grid(&self) -> &Arc<Grid> {
        &self.grid
    }

    pub fn dock(&self) -> &[DockTile] {
        &self.dock
    }

    pub fn pages(&self) -> &[Arc<Page>] {
        &self.pages
    }

    pub fn read_only(&self) -> Option<&ReadOnly> {
        self.read_only.as_ref()
    }

    pub(crate) fn dock_arc(&self) -> &Arc<Vec<DockTile>> {
        &self.dock
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_grid_is_the_iphone_grid() {
        let g = Grid::default();
        assert_eq!(
            (
                g.cols,
                g.rows,
                g.dock_slots,
                g.folder_page_slots,
                g.max_pages
            ),
            (4, 6, 4, 9, 15)
        );
        assert_eq!(g.cells(), 24);
        assert_eq!(g.source, GridSource::Defaults);
    }
}
