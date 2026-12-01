//! Pages, grid and the layout (O§2.3).
//!
//! A `Layout` comes from two places. `decode` builds one leniently: device reality outranks our
//! model of it, so the result may break a limit, and then it is locked or view-only. [`Layout::new`]
//! is the checked constructor. Every edit goes through it, so a layout an edit returns meets
//! every limit.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use plist::Value;

use crate::id::{Cell, FolderKey, ItemId, PageKey};
use crate::item::{DockTile, Folder, FolderPage, Tile};
use crate::place::{PlaceError, place_page};
use crate::raw::{RawDict, ValueDebug, Volatile, entries_hash, repr_digest, same_repr};

/// The raw content of a container that holds something decode does not fully model (a bare
/// string, a widget-like entry in a folder or the dock, an empty or malformed folder page).
///
/// Such a container is locked or read-only, so no edit changes it, and the draft keeps the
/// entries of the read it came from. The target of a write holds them as they are (O§6).
///
/// `==` is [`same_repr`] with every key counted: true only when the write path would send the
/// same bytes. Decode reuses an earlier page only then.
#[derive(Clone)]
pub(crate) struct Exact {
    /// [`entries_hash`] of every entry, in order. Canonical keys (G5) use it.
    pub(crate) hash: u128,
    /// Every entry, as the phone sent it.
    pub(crate) entries: Arc<[Value]>,
}

impl fmt::Debug for Exact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Exact")
            .field("hash", &self.hash)
            .field(
                "entries",
                &self.entries.iter().map(ValueDebug).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Exact {
    pub(crate) fn of(entries: &[Value]) -> Self {
        Self {
            hash: entries_hash(entries),
            entries: Arc::from(entries),
        }
    }

    /// No one changed it: the same entries, apart from the volatile field at any depth.
    /// `replay` uses this.
    pub(crate) fn unchanged(&self, other: &Self) -> bool {
        self.same(other, Volatile::Skipped)
    }

    /// The raw entries of two versions of one container (the dock or a page) are unchanged:
    /// both modeled whole, or both kept raw and [`Exact::unchanged`]. `diff` and `replay` judge
    /// every container's unmodeled content with this one predicate.
    pub(crate) fn both_unchanged(a: Option<&Self>, b: Option<&Self>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => a.unchanged(b),
            _ => false,
        }
    }

    fn same(&self, other: &Self, v: Volatile) -> bool {
        // The hash leaves out key order and the volatile field, so it is a filter only.
        Arc::ptr_eq(&self.entries, &other.entries)
            || (self.hash == other.hash && same_repr(&self.entries, &other.entries, v))
    }
}

impl PartialEq for Exact {
    fn eq(&self, other: &Self) -> bool {
        self.same(other, Volatile::Counted)
    }
}

/// The top-level form of the reply a layout came from (spec §2.2). The target of a write is
/// compared in this form, so a read in another form is a mismatch (O§6).
///
/// `==` compares a verbatim reply with [`same_repr`], every key counted, as [`Exact`] does.
#[derive(Clone)]
pub(crate) enum TopForm {
    /// `[dock, page, ...]`, the form a phone sends. Also the form of a layout no read made.
    List,
    /// The legacy `{buttonBar, iconLists[, ignored]}`. `ignored` says whether the key was there.
    Dict { ignored: bool },
    /// A top level decode does not model (G3). The layout is read-only, and its target is the
    /// whole reply as the phone sent it.
    Verbatim(Arc<Value>),
}

impl fmt::Debug for TopForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::List => f.write_str("List"),
            Self::Dict { ignored } => f.debug_struct("Dict").field("ignored", ignored).finish(),
            Self::Verbatim(v) => f.debug_tuple("Verbatim").field(&ValueDebug(v)).finish(),
        }
    }
}

impl PartialEq for TopForm {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::List, Self::List) => true,
            (Self::Dict { ignored: a }, Self::Dict { ignored: b }) => a == b,
            (Self::Verbatim(a), Self::Verbatim(b)) => same_repr(
                std::slice::from_ref(a),
                std::slice::from_ref(b),
                Volatile::Counted,
            ),
            _ => false,
        }
    }
}

/// The most entries one container holds, and the most pages one folder has, in a layout tidy
/// edits. A larger layout is view-only ([`ReadOnly::TooLarge`]), and [`Layout::new`] refuses one.
/// Nothing is cut to fit.
pub const MAX_PLACES: usize = 256;

/// [`Grid::folder_max_pages`] when the phone gives no cap: [`MAX_PLACES`].
pub(crate) const FOLDER_PAGES_UNCAPPED: u16 = 256;
const _: () = assert!(FOLDER_PAGES_UNCAPPED as usize == MAX_PLACES);

/// Where the grid numbers came from. There is no mix: a metrics reply gives every number or
/// none ([`Grid::from_metrics`]).
#[derive(Clone, Debug, PartialEq)]
pub enum GridSource {
    /// Spec §4 defaults. The phone's metrics were not read. For the sim and the demo only: a
    /// write to a phone never uses them (see [`crate::metrics`]).
    Defaults,
    /// `getHomeScreenIconMetrics` reply (spec §1.3), as [`Grid::from_metrics`] parsed it.
    Metrics(RawDict),
}

/// Most pages a phone keeps (P15). iOS drops every page after the 15th of a write, so a write is
/// capped here whatever a grid says: [`Grid::page_cap`].
pub const DEVICE_MAX_PAGES: u8 = 15;

/// Grid limits of one phone. Plain data in PR 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub cols: u8,
    pub rows: u8,
    pub dock_slots: u8,
    /// Icons per folder page. Unverified, OQ10.
    pub folder_page_slots: u8,
    /// Most pages a folder may have in a write: the phone's `homeScreenIconFolderMaxPages`, or
    /// [`MAX_PLACES`] when the reply has none (and in the defaults). Validation
    /// ([`Violation::FolderTooManyPages`](crate::Violation::FolderTooManyPages)) and the wire
    /// self-check (K5) hold a write to it; [`Layout::new`] holds a layout to [`MAX_PLACES`] only.
    pub folder_max_pages: u16,
    /// Pages the grid reports. A write is held to [`Grid::page_cap`], never more than
    /// [`DEVICE_MAX_PAGES`].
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
            folder_max_pages: FOLDER_PAGES_UNCAPPED,
            max_pages: DEVICE_MAX_PAGES,
            source: GridSource::Defaults,
        }
    }
}

impl Grid {
    /// Cells on one page.
    pub fn cells(&self) -> u16 {
        u16::from(self.cols) * u16::from(self.rows)
    }

    /// Most pages a write may carry: `max_pages`, never more than [`DEVICE_MAX_PAGES`] (P15).
    /// [`Grid::from_metrics`] refuses a reply that reports more; a grid built by hand may still
    /// say more, and the phone drops the pages after the 15th.
    pub fn page_cap(&self) -> u8 {
        self.max_pages.min(DEVICE_MAX_PAGES)
    }

    /// The SHA-256 of the grid under its `==`. See [`GridDigest`].
    pub fn digest(&self) -> GridDigest {
        use sha2::Digest;
        // Every field, so a new one cannot be left out.
        let Self {
            cols,
            rows,
            dock_slots,
            folder_page_slots,
            folder_max_pages,
            max_pages,
            source,
        } = self;
        let mut h = sha2::Sha256::new();
        h.update(b"tidy-grid-1\0");
        h.update([*cols, *rows, *dock_slots, *folder_page_slots, *max_pages]);
        h.update(folder_max_pages.to_be_bytes());
        match source {
            GridSource::Defaults => h.update([0]),
            GridSource::Metrics(m) => {
                h.update([1]);
                h.update(repr_digest(m));
            }
        }
        GridDigest(h.finalize().into())
    }
}

/// The SHA-256 of a [`Grid`] under its `==`: every number and the metrics reply it came from,
/// key order included. Two grids a readback calls equal have one digest; two it does not have
/// two (barring a SHA-256 collision).
///
/// The apply journal keeps the digest of the grid the draft was laid out on. A readback on any
/// other grid is a mismatch ([`Session::compare_readback`](crate::Session::compare_readback)),
/// so recovery after a crash needs this grid too before it says a write landed or did not.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GridDigest(pub(crate) [u8; 32]);

impl GridDigest {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 64 lowercase hex digits.
    pub fn to_hex(&self) -> String {
        crate::journal::hex(&self.0)
    }

    /// The value of 64 lowercase hex digits, as [`GridDigest::to_hex`] writes it.
    pub fn from_hex(s: &str) -> Option<Self> {
        crate::journal::hex32(s).map(Self)
    }
}

impl std::fmt::Debug for GridDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GridDigest({})", &self.to_hex()[..16])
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
///
/// Plain data. [`Layout::new`] checks that each pin names a pinnable tile of its page and that
/// the pins do not overlap.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pins(Vec<(ItemId, Cell)>);

impl Pins {
    /// Pins in the given order. Nothing is checked here.
    pub fn new(pins: Vec<(ItemId, Cell)>) -> Self {
        Self(pins)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &(ItemId, Cell)> {
        self.0.iter()
    }

    /// The pinned cell of `id`.
    pub fn get(&self, id: &ItemId) -> Option<Cell> {
        self.0.iter().find(|(i, _)| i == id).map(|(_, c)| *c)
    }

    /// Pin `id` at `cell`, replacing an earlier pin of the same item.
    pub(crate) fn set(&mut self, id: ItemId, cell: Cell) {
        match self.0.iter_mut().find(|(i, _)| *i == id) {
            Some(entry) => entry.1 = cell,
            None => self.0.push((id, cell)),
        }
    }

    /// Remove the pin of `id`. Returns whether there was one.
    pub(crate) fn remove(&mut self, id: &ItemId) -> bool {
        let before = self.0.len();
        self.0.retain(|(i, _)| i != id);
        self.0.len() != before
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    pub(crate) key: PageKey,
    pub(crate) tiles: Vec<Tile>,
    pub(crate) pins: Pins,
    pub(crate) lock: Option<PageLock>,
    /// `Some` when the page holds something decode does not fully model, folders included.
    /// Such a page is always locked. A re-read reuses the key of a page with no modeled item
    /// only when this matches (G5): with no members there is nothing else to match on.
    pub(crate) exact: Option<Exact>,
}

impl Page {
    /// An unlocked page. Only `decode` can lock a page.
    pub fn new(key: PageKey, tiles: Vec<Tile>, pins: Pins) -> Self {
        Self {
            key,
            tiles,
            pins,
            lock: None,
            exact: None,
        }
    }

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

    /// The page's entries as the phone sent them, when decode did not fully model the page (see
    /// [`Page::lock`]). `None` for a page decode modeled whole.
    pub fn raw_entries(&self) -> Option<&[Value]> {
        self.exact.as_ref().map(|e| &*e.entries)
    }

    /// No one changed what the page holds apart from its tiles and pins: the same lock, and the
    /// same raw entries ([`Exact::unchanged`]) when decode did not fully model it. A page with
    /// no modeled tile can differ here only. `diff` and `replay` both use this.
    pub(crate) fn same_untiled(&self, other: &Self) -> bool {
        self.lock == other.lock && Exact::both_unchanged(self.exact.as_ref(), other.exact.as_ref())
    }

    /// No items at all. A locked page is never empty: it holds the item that locked it, even
    /// when that item has no tile (a bare string, say).
    pub(crate) fn is_empty(&self) -> bool {
        self.lock.is_none() && self.tiles.is_empty()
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
    /// A container holds more entries, or a folder more pages, than tidy edits
    /// ([`MAX_PLACES`]). Tidy shows such a shape and never writes it (G3).
    TooLarge,
}

/// A layout breaks a limit. See [`Layout::new`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    /// Zero columns, zero rows, zero dock slots, zero folder page slots, zero folder pages, or
    /// more than 32 cells.
    #[error(
        "grid {cols} x {rows} with {dock_slots} dock, {folder_page_slots} folder slots and {folder_max_pages} folder pages is not usable"
    )]
    BadGrid {
        cols: u8,
        rows: u8,
        dock_slots: u8,
        folder_page_slots: u8,
        folder_max_pages: u16,
    },
    #[error("dock has {found} items, the grid allows {max} (P16)")]
    DockOverCapacity { found: usize, max: u8 },
    #[error("layout has {found} pages, the grid allows {max} (P15)")]
    TooManyPages { found: usize, max: u8 },
    #[error("two pages share key {}", .0.get())]
    DuplicatePageKey(PageKey),
    #[error("item appears more than once: {0:?}")]
    DuplicateId(ItemId),
    #[error("page {} does not fit: {error}", .page.get())]
    PageDoesNotFit { page: PageKey, error: PlaceError },
    #[error("a pin on page {} is on an item that cannot be pinned: {item:?}", .page.get())]
    PinNotPinnable { page: PageKey, item: ItemId },
    #[error("folder {} has no pages", .0.get())]
    EmptyFolder(FolderKey),
    #[error("folder {} has {found} icons on one page, the grid allows {max}", .folder.get())]
    FolderPageOverCapacity {
        folder: FolderKey,
        found: usize,
        max: u8,
    },
    /// A folder has more pages, or a locked page more tiles, than tidy edits.
    #[error("{found} entries in one container, tidy edits at most {MAX_PLACES}")]
    TooManyEntries { found: usize },
}

/// The Home Screen. Fields are private.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    grid: Arc<Grid>,
    dock: Arc<Vec<DockTile>>,
    pages: Vec<Arc<Page>>,
    read_only: Option<ReadOnly>,
    /// As `Page::exact`, for the dock. Such a layout is read-only.
    dock_exact: Option<Exact>,
    /// The top-level entries decode does not know (G3). Such a layout is read-only.
    top_exact: Option<Exact>,
    form: TopForm,
}

impl Layout {
    /// The checked constructor, and the only one outside `decode`. Every edit returns through it.
    ///
    /// Empty pages are dropped (P17). A locked page is never empty (see [`Page::lock`]). Then it
    /// checks:
    ///
    /// - the grid is usable (1 to 32 cells, a folder page holds at least 1 icon);
    /// - the dock has at most `dock_slots` items, the layout at most `max_pages` pages (P15, P16);
    /// - page keys and item ids are unique, over the dock, pages and folders;
    /// - every folder has a page, and no folder page is over `folder_page_slots`;
    /// - no folder has more than [`MAX_PLACES`] pages, and no locked page or locked folder page
    ///   more than [`MAX_PLACES`] entries;
    /// - every page places in 2-D with its pins ([`place_page`], P16);
    /// - every pin is on a pinnable tile of its page.
    ///
    /// A locked page (see [`PageLock`]) is shown as the phone sent it. It keeps its place, and
    /// only the page key and id checks look at it. The result is never read-only.
    pub fn new(
        grid: Arc<Grid>,
        dock: Arc<Vec<DockTile>>,
        pages: Vec<Arc<Page>>,
    ) -> Result<Self, LayoutError> {
        check_grid(&grid)?;
        if dock.len() > usize::from(grid.dock_slots) {
            return Err(LayoutError::DockOverCapacity {
                found: dock.len(),
                max: grid.dock_slots,
            });
        }
        let pages: Vec<Arc<Page>> = pages.into_iter().filter(|p| !p.is_empty()).collect();
        if pages.len() > usize::from(grid.max_pages) {
            return Err(LayoutError::TooManyPages {
                found: pages.len(),
                max: grid.max_pages,
            });
        }

        let mut keys = HashSet::with_capacity(pages.len());
        let mut ids = HashSet::new();
        for t in dock.iter() {
            check_dock_tile(t, &grid, &mut ids)?;
        }
        for p in &pages {
            if !keys.insert(p.key) {
                return Err(LayoutError::DuplicatePageKey(p.key));
            }
            check_page(p, &grid, &mut ids)?;
        }
        Ok(Self {
            grid,
            dock,
            pages,
            read_only: None,
            dock_exact: None,
            top_exact: None,
            form: TopForm::List,
        })
    }

    /// `self` in another top-level form. Edits keep the form of the read.
    pub(crate) fn with_form(mut self, form: TopForm) -> Self {
        self.form = form;
        self
    }

    /// Decode output. Limits are not enforced: device reality outranks our model of it.
    pub(crate) fn from_decoded(
        grid: Arc<Grid>,
        dock: Arc<Vec<DockTile>>,
        pages: Vec<Arc<Page>>,
        read_only: Option<ReadOnly>,
        dock_exact: Option<Exact>,
        top_exact: Option<Exact>,
        form: TopForm,
    ) -> Self {
        Self {
            grid,
            dock,
            pages,
            read_only,
            dock_exact,
            top_exact,
            form,
        }
    }

    pub(crate) fn form(&self) -> &TopForm {
        &self.form
    }

    pub(crate) fn dock_exact(&self) -> Option<&Exact> {
        self.dock_exact.as_ref()
    }

    /// The dock's entries as the phone sent them, when decode did not fully model the dock (an
    /// item no dock type holds, such as a nested list). Such a layout is view-only
    /// ([`ReadOnly::DockDoesNotFitModel`]). `None` for a dock decode modeled whole.
    pub fn dock_raw_entries(&self) -> Option<&[Value]> {
        self.dock_exact.as_ref().map(|e| &*e.entries)
    }

    /// No one changed what the dock holds apart from its tiles: the same raw entries
    /// ([`Exact::unchanged`]) when decode did not fully model it, as [`Page::same_untiled`] for
    /// a page. `diff` and `replay` both use this.
    pub(crate) fn same_untiled_dock(&self, other: &Self) -> bool {
        Exact::both_unchanged(self.dock_exact(), other.dock_exact())
    }

    pub(crate) fn top_exact(&self) -> Option<&Exact> {
        self.top_exact.as_ref()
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

pub(crate) fn check_grid(g: &Grid) -> Result<(), LayoutError> {
    let cells = g.cells();
    if g.cols == 0
        || g.rows == 0
        || g.dock_slots == 0
        || g.folder_page_slots == 0
        || g.folder_max_pages == 0
        || cells > 32
    {
        return Err(LayoutError::BadGrid {
            cols: g.cols,
            rows: g.rows,
            dock_slots: g.dock_slots,
            folder_page_slots: g.folder_page_slots,
            folder_max_pages: g.folder_max_pages,
        });
    }
    Ok(())
}

fn claim(ids: &mut HashSet<ItemId>, id: ItemId) -> Result<(), LayoutError> {
    if ids.insert(id.clone()) {
        Ok(())
    } else {
        Err(LayoutError::DuplicateId(id))
    }
}

/// Ids of a folder and its icons. With `limits`, also its page and icon counts.
fn check_folder(
    f: &Folder,
    limits: Option<&Grid>,
    ids: &mut HashSet<ItemId>,
) -> Result<(), LayoutError> {
    claim(ids, f.id())?;
    for icon in f.icons() {
        claim(ids, icon.id.clone())?;
    }
    let widest = f.pages.iter().map(FolderPage::len).max().unwrap_or(0);
    let found = f.pages.len().max(widest);
    if found > MAX_PLACES {
        return Err(LayoutError::TooManyEntries { found });
    }
    if let Some(g) = limits {
        if f.pages.is_empty() {
            return Err(LayoutError::EmptyFolder(f.key));
        }
        if let Some(p) = f
            .pages
            .iter()
            .find(|p| p.len() > usize::from(g.folder_page_slots))
        {
            return Err(LayoutError::FolderPageOverCapacity {
                folder: f.key,
                found: p.len(),
                max: g.folder_page_slots,
            });
        }
    }
    Ok(())
}

fn check_dock_tile(t: &DockTile, g: &Grid, ids: &mut HashSet<ItemId>) -> Result<(), LayoutError> {
    match t {
        DockTile::Icon(i) => claim(ids, i.id.clone()),
        DockTile::Folder(f) => check_folder(f, Some(g), ids),
    }
}

fn check_page(p: &Page, g: &Grid, ids: &mut HashSet<ItemId>) -> Result<(), LayoutError> {
    if p.tiles.len() > MAX_PLACES {
        return Err(LayoutError::TooManyEntries {
            found: p.tiles.len(),
        });
    }
    let limits = p.lock.is_none().then_some(g);
    for t in &p.tiles {
        match t {
            Tile::Folder(f) => check_folder(f, limits, ids)?,
            other => claim(ids, other.id())?,
        }
    }
    if p.lock.is_some() {
        return Ok(());
    }
    for (id, _) in p.pins.iter() {
        if let Some(t) = p.tiles.iter().find(|t| t.id() == *id)
            && !t.is_pinnable()
        {
            return Err(LayoutError::PinNotPinnable {
                page: p.key,
                item: id.clone(),
            });
        }
    }
    place_page(g, &p.tiles, &p.pins)
        .map_err(|error| LayoutError::PageDoesNotFit { page: p.key, error })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::KeyAlloc;
    use crate::item::WidgetSize::{Large, Medium};
    use crate::testkit::{
        apps_page, dock, folder, icon, id, layout, locked, page, unknown, web_clip, wid,
    };

    fn new(dock: Vec<DockTile>, pages: Vec<Arc<Page>>) -> Result<Layout, LayoutError> {
        Layout::new(Arc::new(Grid::default()), Arc::new(dock), pages)
    }

    /// Review round 2 (PR 14), finding 2: the journal's grid evidence. Two grids have one digest
    /// exactly when they are `==`, the test a readback makes (`Mismatch` at `Site::Grid`):
    /// every number, the source, and the metrics reply with its key order and values.
    #[test]
    fn the_grid_digest_follows_grid_equality() {
        let metrics = |pairs: &[(&str, i64)]| {
            let d: plist::Dictionary = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), Value::from(*v)))
                .collect();
            GridSource::Metrics(RawDict::new(d))
        };
        let base = Grid::default();
        let with = |f: &dyn Fn(&mut Grid)| {
            let mut g = base.clone();
            f(&mut g);
            g
        };
        let grids = [
            base.clone(),
            with(&|g| g.cols = 5),
            with(&|g| g.rows = 7),
            with(&|g| g.dock_slots = 5),
            with(&|g| g.folder_page_slots = 16),
            with(&|g| g.folder_max_pages = 3),
            with(&|g| g.max_pages = 14),
            with(&|g| g.source = metrics(&[("a", 1), ("b", 2)])),
            with(&|g| g.source = metrics(&[("b", 2), ("a", 1)])),
            with(&|g| g.source = metrics(&[("a", 1), ("b", 3)])),
        ];
        for (i, a) in grids.iter().enumerate() {
            for (j, b) in grids.iter().enumerate() {
                assert_eq!(a == b, a.digest() == b.digest(), "{i} {j}");
            }
            assert_eq!(a.digest(), a.clone().digest());
        }
        let d = base.digest();
        assert_eq!(GridDigest::from_hex(&d.to_hex()), Some(d));
        assert_eq!(format!("{d:?}").len(), "GridDigest()".len() + 16);
    }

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

    #[test]
    fn a_valid_layout_is_accepted_and_not_read_only() {
        let mut k = KeyAlloc::new();
        let l = new(dock(&[1, 2, 3, 4]), vec![apps_page(&mut k, 10, 24)]).unwrap();
        assert_eq!(l.pages().len(), 1);
        assert_eq!(l.read_only(), None);
    }

    #[test]
    fn empty_pages_are_dropped() {
        let mut k = KeyAlloc::new();
        let l = new(
            vec![],
            vec![
                page(&mut k, vec![]),
                apps_page(&mut k, 1, 2),
                page(&mut k, vec![]),
            ],
        )
        .unwrap();
        assert_eq!(l.pages().len(), 1);
    }

    #[test]
    fn a_folder_with_more_pages_than_a_place_can_name_is_refused() {
        let mut k = KeyAlloc::new();
        let numbers: Vec<[u32; 1]> = (0..=u32::try_from(MAX_PLACES).unwrap())
            .map(|n| [n])
            .collect();
        let pages: Vec<&[u32]> = numbers.iter().map(<[u32; 1]>::as_slice).collect();
        let at = folder(&mut k, &pages[..MAX_PLACES]);
        let p = page(&mut k, vec![Tile::Folder(at)]);
        assert!(new(vec![], vec![p]).is_ok());
        let over = folder(&mut k, &pages);
        let p = page(&mut k, vec![Tile::Folder(over.clone())]);
        assert_eq!(
            new(vec![], vec![p]),
            Err(LayoutError::TooManyEntries {
                found: MAX_PLACES + 1
            })
        );
        assert_eq!(
            new(vec![DockTile::Folder(over)], vec![]),
            Err(LayoutError::TooManyEntries {
                found: MAX_PLACES + 1
            })
        );
    }

    #[test]
    fn dock_over_slots_is_refused() {
        assert_eq!(
            new(dock(&[1, 2, 3, 4, 5]), vec![]),
            Err(LayoutError::DockOverCapacity { found: 5, max: 4 })
        );
    }

    #[test]
    fn more_than_max_pages_is_refused() {
        let mut k = KeyAlloc::new();
        let pages: Vec<_> = (0..16).map(|i| apps_page(&mut k, i * 10, 1)).collect();
        assert_eq!(
            new(vec![], pages[..15].to_vec()).map(|l| l.pages().len()),
            Ok(15)
        );
        assert_eq!(
            new(vec![], pages),
            Err(LayoutError::TooManyPages { found: 16, max: 15 })
        );
    }

    #[test]
    fn empty_pages_do_not_count_toward_max_pages() {
        let mut k = KeyAlloc::new();
        let mut pages: Vec<_> = (0..15).map(|i| apps_page(&mut k, i * 10, 1)).collect();
        pages.push(page(&mut k, vec![]));
        assert!(new(vec![], pages).is_ok());
    }

    #[test]
    fn page_over_24_cells_is_refused() {
        let mut k = KeyAlloc::new();
        let p = apps_page(&mut k, 1, 25);
        let key = p.key();
        assert_eq!(
            new(vec![], vec![p]),
            Err(LayoutError::PageDoesNotFit {
                page: key,
                error: PlaceError::Unplaceable { tile: 24 }
            })
        );
    }

    #[test]
    fn page_that_fits_by_count_but_not_in_2d_is_refused() {
        let mut k = KeyAlloc::new();
        let mut p = Page::new(
            k.page().unwrap(),
            vec![wid(Medium, 9), icon(1), icon(2), icon(3)],
            Pins::new(vec![
                (id(1), Cell::new(1).unwrap()),
                (id(2), Cell::new(9).unwrap()),
                (id(3), Cell::new(17).unwrap()),
            ]),
        );
        assert!(matches!(
            new(vec![], vec![Arc::new(p.clone())]),
            Err(LayoutError::PageDoesNotFit {
                error: PlaceError::Unplaceable { tile: 0 },
                ..
            })
        ));
        p.pins.remove(&id(2));
        assert!(new(vec![], vec![Arc::new(p)]).is_ok());
    }

    #[test]
    fn two_large_widgets_do_not_fit() {
        let mut k = KeyAlloc::new();
        let p = page(&mut k, vec![wid(Large, 1), wid(Large, 2)]);
        assert!(matches!(
            new(vec![], vec![p]),
            Err(LayoutError::PageDoesNotFit { .. })
        ));
    }

    #[test]
    fn folder_page_over_slots_is_refused() {
        let mut k = KeyAlloc::new();
        let ok = folder(&mut k, &[&[1, 2, 3, 4, 5, 6, 7, 8, 9]]);
        assert!(new(vec![], vec![page(&mut k, vec![Tile::Folder(ok)])]).is_ok());
        let big = folder(&mut k, &[&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]]);
        let key = big.key();
        assert_eq!(
            new(vec![], vec![page(&mut k, vec![Tile::Folder(big)])]),
            Err(LayoutError::FolderPageOverCapacity {
                folder: key,
                found: 10,
                max: 9
            })
        );
    }

    #[test]
    fn dock_folder_is_checked_like_a_page_folder() {
        let mut k = KeyAlloc::new();
        let big = folder(&mut k, &[&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]]);
        assert!(matches!(
            new(vec![DockTile::Folder(big)], vec![]),
            Err(LayoutError::FolderPageOverCapacity { .. })
        ));
    }

    #[test]
    fn a_folder_without_pages_is_refused() {
        let mut k = KeyAlloc::new();
        let mut f = folder(&mut k, &[&[1]]);
        let key = f.key();
        f.pages.clear();
        assert_eq!(
            new(vec![], vec![page(&mut k, vec![Tile::Folder(f)])]),
            Err(LayoutError::EmptyFolder(key))
        );
    }

    #[test]
    fn duplicate_ids_are_refused_across_dock_pages_and_folders() {
        let mut k = KeyAlloc::new();
        let p1 = apps_page(&mut k, 1, 2);
        let p2 = apps_page(&mut k, 2, 2);
        assert_eq!(
            new(vec![], vec![p1.clone(), p2]),
            Err(LayoutError::DuplicateId(id(2)))
        );
        assert_eq!(
            new(dock(&[1]), vec![p1.clone()]),
            Err(LayoutError::DuplicateId(id(1)))
        );
        let f = folder(&mut k, &[&[2]]);
        assert_eq!(
            new(vec![], vec![p1, page(&mut k, vec![Tile::Folder(f)])]),
            Err(LayoutError::DuplicateId(id(2)))
        );
    }

    #[test]
    fn duplicate_page_keys_are_refused() {
        let mut k = KeyAlloc::new();
        let p = apps_page(&mut k, 1, 1);
        let mut q = (*apps_page(&mut k, 5, 1)).clone();
        q.key = p.key;
        assert_eq!(
            new(vec![], vec![p.clone(), Arc::new(q)]),
            Err(LayoutError::DuplicatePageKey(p.key))
        );
    }

    #[test]
    fn pins_need_a_pinnable_tile_on_the_page() {
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[5]]);
        let fid = f.id();
        let tiles = vec![
            icon(1),
            Tile::Icon(web_clip(2)),
            Tile::Icon(unknown(3)),
            wid(Medium, 4),
            Tile::Folder(f),
        ];
        let key = k.page().unwrap();
        let with = |item: ItemId| {
            let pins = Pins::new(vec![(item, Cell::new(20).unwrap())]);
            new(vec![], vec![Arc::new(Page::new(key, tiles.clone(), pins))])
        };
        assert!(with(id(1)).is_ok());
        assert!(with(id(2)).is_ok());
        for bad in [id(3), id(4), fid] {
            assert_eq!(
                with(bad.clone()),
                Err(LayoutError::PinNotPinnable {
                    page: key,
                    item: bad
                })
            );
        }
        assert!(matches!(
            with(id(9)),
            Err(LayoutError::PageDoesNotFit {
                error: PlaceError::PinNotOnPage(_),
                ..
            })
        ));
    }

    #[test]
    fn two_pins_on_one_cell_are_refused() {
        let mut k = KeyAlloc::new();
        let c = Cell::new(3).unwrap();
        let pins = Pins::new(vec![(id(1), c), (id(2), c)]);
        let p = Arc::new(Page::new(k.page().unwrap(), vec![icon(1), icon(2)], pins));
        assert!(matches!(
            new(vec![], vec![p]),
            Err(LayoutError::PageDoesNotFit {
                error: PlaceError::PinOverlap(_),
                ..
            })
        ));
    }

    #[test]
    fn bad_grids_are_refused() {
        let bad = |g: Grid| Layout::new(Arc::new(g), Arc::new(vec![]), vec![]);
        for g in [
            Grid {
                cols: 0,
                ..Grid::default()
            },
            Grid {
                rows: 0,
                ..Grid::default()
            },
            Grid {
                cols: 8,
                rows: 5,
                ..Grid::default()
            },
            Grid {
                folder_page_slots: 0,
                ..Grid::default()
            },
            Grid {
                folder_max_pages: 0,
                ..Grid::default()
            },
        ] {
            assert!(matches!(bad(g), Err(LayoutError::BadGrid { .. })));
        }
        let wide = Grid {
            cols: 8,
            rows: 4,
            ..Grid::default()
        };
        assert!(bad(wide).is_ok());
    }

    #[test]
    fn a_locked_page_is_exempt_from_fit_and_pin_checks() {
        let mut k = KeyAlloc::new();
        let over = apps_page(&mut k, 1, 30);
        let l = locked(&over, PageLock::DoesNotFitModel);
        let out = new(dock(&[100]), vec![l.clone()]).unwrap();
        assert!(Arc::ptr_eq(&out.pages()[0], &l));
        // Ids still must be unique.
        let dup = apps_page(&mut k, 29, 2);
        assert_eq!(
            new(vec![], vec![l, dup]),
            Err(LayoutError::DuplicateId(id(29)))
        );
    }

    #[test]
    fn a_locked_page_without_tiles_is_kept() {
        let mut k = KeyAlloc::new();
        let bare = locked(&page(&mut k, vec![]), PageLock::DoesNotFitModel);
        let out = new(vec![], vec![apps_page(&mut k, 1, 2), bare.clone()]).unwrap();
        assert_eq!(out.pages().len(), 2);
        assert!(Arc::ptr_eq(&out.pages()[1], &bare));
    }

    #[test]
    fn pins_get_set_remove() {
        let mut p = Pins::default();
        let (a, b) = (Cell::new(1).unwrap(), Cell::new(2).unwrap());
        p.set(id(1), a);
        p.set(id(1), b);
        assert_eq!((p.len(), p.get(&id(1))), (1, Some(b)));
        assert!(p.remove(&id(1)));
        assert!(!p.remove(&id(1)));
        assert!(p.is_empty());
    }

    #[test]
    fn layout_helper_builds_a_valid_layout() {
        let mut k = KeyAlloc::new();
        let l = layout(dock(&[1]), vec![apps_page(&mut k, 10, 3)]);
        assert_eq!(l.dock().len(), 1);
    }
}
