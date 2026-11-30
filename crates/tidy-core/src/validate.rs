//! `validate` (O§4): the checks that need the device context, before any write.
//!
//! Structural limits live in [`Layout::new`], so a layout an edit made already meets them. This
//! module adds what needs the phone: the source read, the fresh inventory, the fresh grid and the
//! switches. It returns every violation it finds, not the first (G7: a blocked write says why).
//!
//! [`Validated`] has no public constructor. It is the only input of
//! [`build_payload`](crate::build_payload).
//!
//! A [`Validator`] keeps its per-page results by page pointer. An edit copies one page and shares
//! the rest (`Arc<Page>`), so a second [`Validator::validate`] of an edited layout checks only the
//! pages that changed.
//!
//! Messages never carry raw app names or ids (G17). [`Violation`] prints ids through
//! [`shown`](crate::untrusted::shown), and its `Debug` is its `Display`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use plist::Value;

use crate::device::Udid;
use crate::id::{Cell, DisplayId, FolderKey, ItemId, PageKey};
use crate::inventory::{InstalledApp, Inventory, InventoryStamp};
use crate::item::{
    Class, DockTile, Folder, Icon, IconKind, Tile, WidgetBody, classify, icon_display_id,
};
use crate::layout::{Grid, GridSource, Layout, Page, Pins, ReadOnly};
use crate::place::place_page;
use crate::raw::{RawDict, RawReply};
use crate::untrusted::shown;
use crate::wire::{IgnoredHidden, StateForm, WebItemRemoval, WireFlags};

/// The read a plan was made from.
#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    pub udid: &'a Udid,
    /// The bytes of the read. A locked page goes back out of these (G3).
    pub reply: &'a RawReply,
    /// The decode of `reply`.
    pub layout: &'a Layout,
}

/// What a write is checked against (O§4).
#[derive(Clone, Copy, Debug)]
pub struct WriteContext<'a> {
    pub source: Source<'a>,
    /// Fresh, with placeholders (P3, P4).
    pub inventory: &'a Inventory,
    /// The phone's grid now. Metrics may differ from the one the session decoded with.
    pub grid: &'a Grid,
    pub flags: &'a WireFlags,
}

/// A reason to refuse a write.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Violation {
    /// The source or the target is view-only (G3).
    ReadOnly(ReadOnly),
    /// The source reply does not match the source layout, so a locked page cannot be sent back.
    SourceUnusable,
    /// A locked page differs from the source, is missing, or is new (P37).
    PageLocked(PageKey),
    /// A web clip or web app of the source is not on the screen any more (P10, C2).
    WebItemRemoved(ItemId),
    /// An app new to the screen is hidden or on the helper list (P11).
    HelperPlaced(DisplayId),
    /// An app new to the screen is not an installed User or System app (P4).
    NotInstalled(DisplayId),
    /// An icon that is not an app appears. Only apps can come from the App Library.
    ItemCreated(ItemId),
    /// A widget, stack or widget-like item appears. Widgets only move or leave (P6).
    WidgetCreated(ItemId),
    /// A pin on something that is not a pinnable tile with an id of its own (spec §6, OQ15).
    PinNotPinnable(ItemId),
    /// The list form cannot say which apps stay off the screen, and it cannot carry pins (P1).
    ListFormUnsafe,
    /// Pins are switched off.
    PinsDisabled,
    /// Pins only work on a 4 x 6 grid (spec §6).
    PinGridUnsupported,
    TooManyPages {
        found: usize,
        max: u8,
    },
    DockFull {
        found: usize,
        max: u8,
    },
    /// The page does not place on the fresh grid (P16).
    PageOverflow(PageKey),
    FolderPageOverflow(FolderKey),
}

fn item_text(id: &ItemId, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match id {
        ItemId::Display(d) => write!(f, "{}", shown(d.as_str())),
        ItemId::Folder(k) => write!(f, "folder #{}", k.get()),
        ItemId::Anon(_) => f.write_str("an item with no id"),
    }
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnly(why) => write!(f, "the layout is view-only ({why:?})"),
            Self::SourceUnusable => f.write_str("the source read does not match its layout"),
            Self::PageLocked(k) => write!(f, "locked page #{} would change (P37)", k.get()),
            Self::WebItemRemoved(id) => {
                f.write_str("web item ")?;
                item_text(id, f)?;
                f.write_str(" would leave the screen (P10)")
            }
            Self::HelperPlaced(id) => {
                write!(
                    f,
                    "hidden helper {} cannot be put on a page (P11)",
                    shown(id.as_str())
                )
            }
            Self::NotInstalled(id) => {
                write!(f, "app {} is not installed (P4)", shown(id.as_str()))
            }
            Self::ItemCreated(id) => {
                f.write_str("new item ")?;
                item_text(id, f)?;
                f.write_str(" is not an app from the App Library")
            }
            Self::WidgetCreated(id) => {
                f.write_str("widget ")?;
                item_text(id, f)?;
                f.write_str(" would be created (P6)")
            }
            Self::PinNotPinnable(id) => {
                f.write_str("cannot pin ")?;
                item_text(id, f)
            }
            Self::ListFormUnsafe => {
                f.write_str("the list form would put apps back on the screen (P1)")
            }
            Self::PinsDisabled => f.write_str("pins are switched off"),
            Self::PinGridUnsupported => f.write_str("pins need a 4 x 6 grid"),
            Self::TooManyPages { found, max } => {
                write!(f, "{found} pages, the grid allows {max} (P15)")
            }
            Self::DockFull { found, max } => {
                write!(f, "{found} dock items, the grid allows {max} (P16)")
            }
            Self::PageOverflow(k) => write!(f, "page #{} does not fit the grid (P16)", k.get()),
            Self::FolderPageOverflow(k) => {
                write!(f, "folder #{} has a page over capacity", k.get())
            }
        }
    }
}

impl fmt::Debug for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// One or more violations. The write does not happen.
#[derive(Clone, PartialEq, Eq)]
pub struct Rejection(Vec<Violation>);

impl Rejection {
    /// Never empty.
    pub fn violations(&self) -> &[Violation] {
        &self.0
    }

    pub fn into_violations(self) -> Vec<Violation> {
        self.0
    }
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "write refused, {} problem(s):", self.0.len())?;
        for v in &self.0 {
            write!(f, " {v};")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for Rejection {}

/// Shown in the change list. Does not block the write.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Warning {
    /// Pages with no pin: a write can close their gaps (P18).
    GapsMayClose { pages: Vec<PageKey> },
    /// A write shows hidden pages (P20).
    HiddenPagesShown,
    /// A stack with a chosen element may lose its choice (P14).
    StackSelectionMayReset { stacks: Vec<ItemId> },
    /// A read cannot show pins, so tidy cannot check them (spec §8.4).
    PinsUnverifiable,
    /// The grid numbers are defaults: the phone's metrics were not read (spec §4).
    GridFromDefaults,
    /// Apps on the screen that the inventory does not list as installed User or System apps
    /// (G6). They do not count as on screen for `ignored`.
    UnconfirmedOnScreen(usize),
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GapsMayClose { pages } => {
                write!(f, "gaps may close on {} page(s) (P18)", pages.len())
            }
            Self::HiddenPagesShown => f.write_str("hidden pages will show (P20)"),
            Self::StackSelectionMayReset { stacks } => {
                write!(
                    f,
                    "{} stack(s) may lose their chosen widget (P14)",
                    stacks.len()
                )
            }
            Self::PinsUnverifiable => f.write_str("pins cannot be verified after the write"),
            Self::GridFromDefaults => {
                f.write_str("the grid size is a default, not read from the phone")
            }
            Self::UnconfirmedOnScreen(n) => {
                write!(f, "{n} app(s) on screen are not in the inventory (G6)")
            }
        }
    }
}

impl fmt::Debug for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// A layout that passed [`validate`]. Private constructor: only `validate` makes one.
#[derive(Clone, Debug)]
pub struct Validated {
    target: Layout,
    udid: Udid,
    grid: Grid,
    flags: WireFlags,
    inventory: InventoryStamp,
    warnings: Vec<Warning>,
    /// Ids of apps on the screen of the target: apps and offloaded icons, dock, pages, folders.
    pub(crate) on_screen: HashSet<DisplayId>,
    /// Apps on the target that are not on the source screen: they come from the App Library.
    pub(crate) new_apps: HashSet<ItemId>,
    /// Web items the target leaves off the screen, allowed by `WebItemRemoval::IgnoredList`.
    pub(crate) removed_web: Vec<DisplayId>,
    /// The raw items of each locked page, as the source sent them (G3).
    pub(crate) locked: HashMap<PageKey, Vec<Value>>,
}

impl Validated {
    pub fn target(&self) -> &Layout {
        &self.target
    }

    pub fn udid(&self) -> &Udid {
        &self.udid
    }

    /// The fresh grid the layout was checked against.
    pub fn grid(&self) -> &Grid {
        &self.grid
    }

    pub fn flags(&self) -> &WireFlags {
        &self.flags
    }

    /// The inventory read the checks used. `build_payload` takes only this one.
    pub fn inventory_stamp(&self) -> InventoryStamp {
        self.inventory
    }

    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }

    /// Swap the target, to test the guards in `build_payload` that `validate` makes unreachable.
    #[cfg(test)]
    pub(crate) fn with_target(mut self, target: Layout) -> Self {
        self.target = target;
        self
    }
}

// ---- walking a layout -----------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Node<'a> {
    Icon(&'a Icon),
    Folder(&'a Folder),
    Other(&'a Tile),
}

fn walk_tile<'a>(t: &'a Tile, f: &mut dyn FnMut(Node<'a>)) {
    match t {
        Tile::Icon(i) => f(Node::Icon(i)),
        Tile::Folder(fo) => walk_folder(fo, f),
        Tile::Widget(_) | Tile::Opaque(_) => f(Node::Other(t)),
    }
}

fn walk_folder<'a>(fo: &'a Folder, f: &mut dyn FnMut(Node<'a>)) {
    f(Node::Folder(fo));
    for i in fo.icons() {
        f(Node::Icon(i));
    }
}

fn walk_dock<'a>(t: &'a DockTile, f: &mut dyn FnMut(Node<'a>)) {
    match t {
        DockTile::Icon(i) => f(Node::Icon(i)),
        DockTile::Folder(fo) => walk_folder(fo, f),
    }
}

fn node_id(n: &Node<'_>) -> ItemId {
    match n {
        Node::Icon(i) => i.id.clone(),
        Node::Folder(f) => f.id(),
        Node::Other(t) => t.id(),
    }
}

/// The id string of an app icon: `displayIdentifier`, else `bundleIdentifier` (P7).
fn app_id(i: &Icon) -> Option<DisplayId> {
    match &i.id {
        ItemId::Display(d) => Some(d.clone()),
        _ => icon_display_id(&i.raw),
    }
}

/// The page lists of a reply, without the empty ones: decode drops empty pages, so the `n`-th
/// list is the `n`-th page of the layout. `None` when the reply has no recognized shape.
fn source_pages(reply: &RawReply) -> Option<Vec<&[Value]>> {
    let lists: &[Value] = match reply.value() {
        Value::Array(a) => a.get(1..)?,
        Value::Dictionary(d) => d.get("iconLists")?.as_array()?,
        _ => return None,
    };
    let mut out = Vec::with_capacity(lists.len());
    for l in lists {
        let items = l.as_array()?;
        if !items.is_empty() {
            out.push(items.as_slice());
        }
    }
    Some(out)
}

/// App ids in raw items: a bare string is an app (the sim and SpringBoard take it), a dictionary
/// is classified like decode does, and a folder is searched. Used for locked pages only, where
/// the model dropped part of the page.
fn raw_apps(items: &[Value], out: &mut Vec<DisplayId>) {
    for v in items {
        match v {
            Value::String(s) => out.extend(DisplayId::parse(s).ok()),
            Value::Dictionary(d) => {
                let raw = RawDict::new(d.clone());
                match classify(&raw) {
                    Class::Folder => {
                        if let Some(Value::Array(lists)) = raw.get("iconLists") {
                            for list in lists.iter().filter_map(Value::as_array) {
                                raw_apps(list, out);
                            }
                        }
                    }
                    Class::Icon(IconKind::App { .. } | IconKind::Offloaded) => {
                        out.extend(icon_display_id(&raw));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// The order the tiles of a page go out in: by cell for a page with pins (P19), else as they
/// are. Without pins the payload does not follow [`place_page`]: it can put a later icon in a
/// hole before an earlier widget, and a read lists tiles in screen order.
pub(crate) fn page_order(
    grid: &Grid,
    tiles: &[Tile],
    pins: &Pins,
) -> Result<Vec<usize>, crate::place::PlaceError> {
    let cells = place_page(grid, tiles, pins)?;
    let mut order: Vec<usize> = (0..tiles.len()).collect();
    if !pins.is_empty() {
        order.sort_by_key(|&i| cells[i]);
    }
    Ok(order)
}

/// Whether SpringBoard can lay the page out when the tiles arrive in `order`, if it keeps the
/// order of the list: each unpinned tile takes the first free spot at or after the one before it,
/// and a pin moves that point forward. [`place_page`] lets a later icon fill a hole an earlier
/// widget skipped, so a page can place there and still not flow. A write that does not flow
/// spills tiles to another page, so validation refuses it `[inf]` (P16). Pins are placed first.
fn flows(grid: &Grid, tiles: &[Tile], pins: &Pins, order: &[usize]) -> bool {
    let fp = grid.footprints();
    let total = fp.cells();
    let mut occupied = 0u32;
    for &i in order {
        let (Some(shape), Some(&(_, cell))) = (
            tiles[i].shape(),
            pins.iter().find(|(id, _)| *id == tiles[i].id()),
        ) else {
            continue;
        };
        match fp.mask(shape, cell) {
            Some(m) if occupied & m == 0 => occupied |= m,
            _ => return false,
        }
    }
    let mut cursor = 0u8;
    for &i in order {
        if let Some(cell) = pins.get(&tiles[i].id()) {
            cursor = cursor.max(cell.get());
            continue;
        }
        let Some(shape) = tiles[i].shape() else {
            return false;
        };
        let spot = (cursor..total).find_map(|c| {
            let m = fp.mask(shape, Cell::new(c)?)?;
            (occupied & m == 0).then_some((c, m))
        });
        let Some((c, m)) = spot else {
            return false;
        };
        occupied |= m;
        cursor = c;
    }
    true
}

// ---- per-page facts -------------------------------------------------------------------------

/// What one page (or the dock) contributes. Depends only on the page and the context, so it is
/// cached by page pointer.
#[derive(Default)]
struct Facts {
    violations: Vec<Violation>,
    apps: Vec<DisplayId>,
    new_apps: Vec<ItemId>,
    web: Vec<ItemId>,
    stacks: Vec<ItemId>,
    pinned: bool,
}

/// Validates layouts against one [`WriteContext`]. Keeps per-page results between calls.
pub struct Validator<'a> {
    cx: WriteContext<'a>,
    source_ids: HashSet<ItemId>,
    source_web: Vec<ItemId>,
    source_ok: bool,
    locked: HashMap<PageKey, Vec<Value>>,
    /// Page pointer to the page (kept alive, so the address is not reused) and its facts.
    cache: HashMap<usize, (Arc<Page>, Arc<Facts>)>,
}

/// More cached pages than this clears the cache. A session holds at most `max_pages` live pages
/// per layout, and undo keeps a bounded number of layouts.
const CACHE_LIMIT: usize = 512;

/// Validate `target` once. See [`Validator`] to keep results between calls.
pub fn validate(target: &Layout, cx: &WriteContext<'_>) -> Result<Validated, Rejection> {
    Validator::new(*cx).validate(target)
}

impl<'a> Validator<'a> {
    pub fn new(cx: WriteContext<'a>) -> Self {
        let src = cx.source.layout;
        let mut source_ids = HashSet::new();
        let mut source_web = Vec::new();
        let mut note = |n: Node<'_>| {
            if let Node::Icon(i) = &n
                && matches!(i.kind, IconKind::WebClip | IconKind::WebApp { .. })
            {
                source_web.push(i.id.clone());
            }
            source_ids.insert(node_id(&n));
        };
        for t in src.dock() {
            walk_dock(t, &mut note);
        }
        for p in src.pages() {
            for t in p.tiles() {
                walk_tile(t, &mut note);
            }
        }
        let (locked, source_ok) = locked_raw(cx.source.reply, src);
        Self {
            cx,
            source_ids,
            source_web,
            source_ok,
            locked,
            cache: HashMap::new(),
        }
    }

    /// Every violation of `target`, or the [`Validated`] layout.
    pub fn validate(&mut self, target: &Layout) -> Result<Validated, Rejection> {
        let mut out = Vec::new();
        self.check_read_only(target, &mut out);
        self.check_locked_pages(target, &mut out);
        let grid = self.cx.grid;
        if target.dock().len() > usize::from(grid.dock_slots) {
            out.push(Violation::DockFull {
                found: target.dock().len(),
                max: grid.dock_slots,
            });
        }
        if target.pages().len() > usize::from(grid.max_pages) {
            out.push(Violation::TooManyPages {
                found: target.pages().len(),
                max: grid.max_pages,
            });
        }

        let mut all: Vec<Arc<Facts>> = Vec::with_capacity(target.pages().len() + 1);
        for p in target.pages() {
            all.push(self.page_facts(p));
        }
        all.push(Arc::new(self.dock_facts(target)));

        let mut agg = Aggregate::default();
        for f in &all {
            agg.add(f);
        }
        out.extend(all.iter().flat_map(|f| f.violations.iter().cloned()));
        let removed_web = self.check_web_items(&agg, &mut out);
        self.check_pins(&agg, &mut out);
        self.check_list_form(&agg, &removed_web, &mut out);
        if !out.is_empty() {
            return Err(Rejection(out));
        }
        Ok(self.finish(target, agg, removed_web))
    }

    fn check_read_only(&self, target: &Layout, out: &mut Vec<Violation>) {
        for l in [self.cx.source.layout, target] {
            if let Some(why) = l.read_only() {
                let v = Violation::ReadOnly(why.clone());
                if !out.contains(&v) {
                    out.push(v);
                }
            }
        }
        if !self.source_ok {
            out.push(Violation::SourceUnusable);
        }
    }

    /// A locked page must equal the source page of its key, and none may go missing (G3, P37).
    fn check_locked_pages(&self, target: &Layout, out: &mut Vec<Violation>) {
        let src = self.cx.source.layout;
        let mut bad: Vec<PageKey> = Vec::new();
        for sp in src.pages().iter().filter(|p| p.lock().is_some()) {
            let same = target
                .pages()
                .iter()
                .find(|p| p.key() == sp.key())
                .is_some_and(|tp| Arc::ptr_eq(tp, sp) || **tp == **sp);
            if !same {
                bad.push(sp.key());
            }
        }
        for tp in target.pages().iter().filter(|p| p.lock().is_some()) {
            let same = src
                .pages()
                .iter()
                .find(|p| p.key() == tp.key())
                .is_some_and(|sp| Arc::ptr_eq(tp, sp) || **tp == **sp);
            if !same && !bad.contains(&tp.key()) {
                bad.push(tp.key());
            }
        }
        out.extend(bad.into_iter().map(Violation::PageLocked));
    }

    fn page_facts(&mut self, page: &Arc<Page>) -> Arc<Facts> {
        let key = Arc::as_ptr(page) as usize;
        if let Some((_, facts)) = self.cache.get(&key) {
            return facts.clone();
        }
        if self.cache.len() >= CACHE_LIMIT {
            self.cache.clear();
        }
        let facts = Arc::new(self.compute_page(page));
        self.cache.insert(key, (page.clone(), facts.clone()));
        facts
    }

    fn compute_page(&self, page: &Page) -> Facts {
        let mut f = Facts::default();
        for t in page.tiles() {
            walk_tile(t, &mut |n| self.node(n, &mut f));
        }
        if page.lock().is_some() {
            // A locked page is not placed or pinned. Its apps come from the raw items, because
            // the model dropped part of it.
            if let Some(raw) = self.locked.get(&page.key()) {
                f.apps.clear();
                raw_apps(raw, &mut f.apps);
            }
            return f;
        }
        let grid = self.cx.grid;
        for (id, _) in page.pins().iter() {
            let pinnable = matches!(id, ItemId::Display(_))
                && page
                    .tiles()
                    .iter()
                    .any(|t| t.id() == *id && t.is_pinnable());
            if !pinnable {
                f.violations.push(Violation::PinNotPinnable(id.clone()));
            }
        }
        f.pinned = !page.pins().is_empty();
        let fits = page_order(grid, page.tiles(), page.pins())
            .is_ok_and(|order| flows(grid, page.tiles(), page.pins(), &order));
        if !fits {
            f.violations.push(Violation::PageOverflow(page.key()));
        }
        f
    }

    fn dock_facts(&self, target: &Layout) -> Facts {
        let mut f = Facts::default();
        for t in target.dock() {
            walk_dock(t, &mut |n| self.node(n, &mut f));
        }
        f
    }

    fn node(&self, n: Node<'_>, f: &mut Facts) {
        match n {
            Node::Icon(i) => self.icon(i, f),
            Node::Folder(fo) => {
                let max = usize::from(self.cx.grid.folder_page_slots);
                if fo.pages().iter().any(|p| p.len() > max) {
                    f.violations.push(Violation::FolderPageOverflow(fo.key()));
                }
            }
            Node::Other(t) => {
                if !self.source_ids.contains(&t.id()) {
                    f.violations.push(Violation::WidgetCreated(t.id()));
                }
                if let Tile::Widget(w) = t
                    && matches!(
                        w.body,
                        WidgetBody::Stack {
                            selected: Some(_),
                            ..
                        }
                    )
                {
                    f.stacks.push(w.id.clone());
                }
            }
        }
    }

    fn icon(&self, i: &Icon, f: &mut Facts) {
        let new = !self.source_ids.contains(&i.id);
        match &i.kind {
            IconKind::App { .. } | IconKind::Offloaded => {
                let Some(id) = app_id(i) else { return };
                if new {
                    f.new_apps.push(i.id.clone());
                    match self.cx.inventory.get(id.as_str()) {
                        Some(a) if a.is_home_eligible() => {
                            if a.is_helper_like() {
                                f.violations.push(Violation::HelperPlaced(id.clone()));
                            }
                        }
                        _ => f.violations.push(Violation::NotInstalled(id.clone())),
                    }
                }
                f.apps.push(id);
            }
            IconKind::WebClip | IconKind::WebApp { .. } => {
                f.web.push(i.id.clone());
                if new {
                    f.violations.push(Violation::ItemCreated(i.id.clone()));
                }
            }
            IconKind::Unknown => {
                if new {
                    f.violations.push(Violation::ItemCreated(i.id.clone()));
                }
            }
        }
    }

    /// Web items of the source that the target dropped (P10). Returns the ones the switch lets go.
    fn check_web_items(&self, agg: &Aggregate, out: &mut Vec<Violation>) -> Vec<DisplayId> {
        let mut allowed = Vec::new();
        for id in self.source_web.iter().filter(|id| !agg.web.contains(*id)) {
            match (self.cx.flags.web_item_removal, id) {
                (WebItemRemoval::IgnoredList, ItemId::Display(d)) => allowed.push(d.clone()),
                _ => out.push(Violation::WebItemRemoved(id.clone())),
            }
        }
        allowed
    }

    fn check_pins(&self, agg: &Aggregate, out: &mut Vec<Violation>) {
        if !agg.pinned {
            return;
        }
        if !self.cx.flags.pins_enabled {
            out.push(Violation::PinsDisabled);
        }
        let g = self.cx.grid;
        if (g.cols, g.rows) != (4, 6) {
            out.push(Violation::PinGridUnsupported);
        }
    }

    /// The list form carries no `ignored`: it is safe only when no installed app is off the
    /// screen, no web item is allowed to leave, and no pin needs `listMetadata`.
    fn check_list_form(
        &self,
        agg: &Aggregate,
        removed_web: &[DisplayId],
        out: &mut Vec<Violation>,
    ) {
        if self.cx.flags.state_form != StateForm::List {
            return;
        }
        let on_screen: HashSet<&DisplayId> = agg.apps.iter().collect();
        let include_hidden = self.cx.flags.ignored_hidden == IgnoredHidden::Include;
        let off_screen =
            self.cx.inventory.home_eligible(include_hidden).any(|a| {
                DisplayId::parse(a.bundle.as_str()).is_ok_and(|id| !on_screen.contains(&id))
            });
        if off_screen || agg.pinned || !removed_web.is_empty() {
            out.push(Violation::ListFormUnsafe);
        }
    }

    fn finish(&self, target: &Layout, agg: Aggregate, removed_web: Vec<DisplayId>) -> Validated {
        let inv = self.cx.inventory;
        let unconfirmed = agg
            .apps
            .iter()
            .filter(|id| {
                !inv.get(id.as_str())
                    .is_some_and(InstalledApp::is_home_eligible)
            })
            .count();
        let mut warnings = Vec::new();
        let unpinned: Vec<PageKey> = target
            .pages()
            .iter()
            .filter(|p| p.pins().is_empty())
            .map(|p| p.key())
            .collect();
        if !unpinned.is_empty() {
            warnings.push(Warning::GapsMayClose { pages: unpinned });
        }
        warnings.push(Warning::HiddenPagesShown);
        if !agg.stacks.is_empty() {
            warnings.push(Warning::StackSelectionMayReset { stacks: agg.stacks });
        }
        if agg.pinned {
            warnings.push(Warning::PinsUnverifiable);
        }
        if self.cx.grid.source == GridSource::Defaults {
            warnings.push(Warning::GridFromDefaults);
        }
        if unconfirmed > 0 {
            warnings.push(Warning::UnconfirmedOnScreen(unconfirmed));
        }
        Validated {
            target: target.clone(),
            udid: self.cx.source.udid.clone(),
            grid: self.cx.grid.clone(),
            flags: *self.cx.flags,
            inventory: inv.stamp(),
            warnings,
            on_screen: agg
                .apps
                .into_iter()
                .filter(|id| {
                    inv.get(id.as_str())
                        .is_some_and(InstalledApp::is_home_eligible)
                })
                .collect(),
            new_apps: agg.new_apps.into_iter().collect(),
            removed_web,
            locked: self.locked.clone(),
        }
    }
}

/// The raw items of each locked page of the source, and whether the reply matches the layout.
fn locked_raw(reply: &RawReply, src: &Layout) -> (HashMap<PageKey, Vec<Value>>, bool) {
    let mut out = HashMap::new();
    if src.pages().iter().all(|p| p.lock().is_none()) {
        return (out, true);
    }
    let Some(lists) = source_pages(reply).filter(|l| l.len() == src.pages().len()) else {
        return (out, false);
    };
    for (p, items) in src.pages().iter().zip(lists) {
        if p.lock().is_some() {
            out.insert(p.key(), items.to_vec());
        }
    }
    (out, true)
}

/// The union of the facts of the dock and all pages.
#[derive(Default)]
struct Aggregate {
    apps: Vec<DisplayId>,
    new_apps: Vec<ItemId>,
    web: HashSet<ItemId>,
    stacks: Vec<ItemId>,
    pinned: bool,
}

impl Aggregate {
    fn add(&mut self, f: &Facts) {
        self.apps.extend(f.apps.iter().cloned());
        self.new_apps.extend(f.new_apps.iter().cloned());
        self.web.extend(f.web.iter().cloned());
        self.stacks.extend(f.stacks.iter().cloned());
        self.pinned |= f.pinned;
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::sync::Arc;

    use bytes::Bytes;

    use super::*;
    use crate::device::RawInventory;
    use crate::inventory::{HelperList, decode_inventory};
    use crate::layout::Grid;
    use crate::session::Session;

    fn xml(body: &str) -> Bytes {
        Bytes::from(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">{body}</plist>"
        ))
    }

    fn app(id: &str) -> String {
        format!(
            "<dict><key>bundleIdentifier</key><string>{id}</string>\
             <key>displayIdentifier</key><string>{id}</string></dict>"
        )
    }

    fn state(dock: &[&str], pages: &[&[&str]]) -> RawReply {
        let list = |ids: &[&str]| {
            format!(
                "<array>{}</array>",
                ids.iter().map(|i| app(i)).collect::<String>()
            )
        };
        let mut body = format!("<array>{}", list(dock));
        for p in pages {
            body.push_str(&list(p));
        }
        body.push_str("</array>");
        RawReply::parse(xml(&body)).unwrap()
    }

    fn inventory(apps: &[(&str, &str)]) -> Inventory {
        let entries = apps.iter().fold(String::new(), |mut out, (id, extra)| {
            let _ = write!(
                out,
                "<key>{id}</key><dict><key>CFBundleIdentifier</key><string>{id}</string>\
                 <key>ApplicationType</key><string>User</string>{extra}</dict>"
            );
            out
        });
        let raw = RawReply::parse(xml(&format!(
            "<dict><key>Status</key><string>Complete</string>\
             <key>LookupResult</key><dict>{entries}</dict></dict>"
        )))
        .unwrap();
        decode_inventory(&RawInventory::new(raw), &HelperList::default()).unwrap()
    }

    const HIDDEN: &str = "<key>SBAppTags</key><array><string>hidden</string></array>";

    struct Fixture {
        udid: Udid,
        reply: RawReply,
        session: Session,
        inv: Inventory,
        grid: Grid,
        flags: WireFlags,
    }

    impl Fixture {
        fn new(reply: RawReply, inv: Inventory) -> Self {
            let session = Session::read(&reply, Arc::new(Grid::default())).unwrap().0;
            Self {
                udid: Udid::parse("00000000-0000000000000000").unwrap(),
                reply,
                session,
                inv,
                grid: Grid::default(),
                flags: WireFlags::default(),
            }
        }

        fn check(&self, target: &Layout) -> Result<Validated, Rejection> {
            validate(
                target,
                &WriteContext {
                    source: Source {
                        udid: &self.udid,
                        reply: &self.reply,
                        layout: self.session.base(),
                    },
                    inventory: &self.inv,
                    grid: &self.grid,
                    flags: &self.flags,
                },
            )
        }
    }

    fn basic() -> Fixture {
        Fixture::new(
            state(&["d.one"], &[&["a.one", "a.two", "a.three"]]),
            inventory(&[
                ("d.one", ""),
                ("a.one", ""),
                ("a.two", ""),
                ("a.three", ""),
                ("a.lib", ""),
                ("a.hid", HIDDEN),
            ]),
        )
    }

    #[test]
    fn the_unchanged_source_validates_with_warnings() {
        let fx = basic();
        let v = fx.check(fx.session.base()).unwrap();
        assert!(v.warnings().contains(&Warning::HiddenPagesShown));
        assert!(v.warnings().contains(&Warning::GridFromDefaults));
        assert!(matches!(v.warnings()[0], Warning::GapsMayClose { .. }));
        assert_eq!(v.on_screen.len(), 4);
        assert!(v.new_apps.is_empty());
    }

    #[test]
    fn an_app_from_the_library_needs_an_installed_visible_app() {
        let mut fx = basic();
        let base = fx.session.base().clone();
        let to = crate::edit::Place {
            container: crate::edit::Container::Page(base.pages()[0].key()),
            index: 0,
        };
        let ok = base
            .from_library(fx.inv.library_icon("a.lib").unwrap(), to)
            .unwrap();
        let v = fx.check(&ok).unwrap();
        assert_eq!(v.new_apps.len(), 1);

        let hidden = base
            .from_library(fx.inv.library_icon("a.hid").unwrap(), to)
            .unwrap();
        let r = fx.check(&hidden).unwrap_err();
        assert!(
            matches!(r.violations(), [Violation::HelperPlaced(_)]),
            "{r}"
        );

        // An id the inventory lacks: the icon is real data, the app is gone.
        let gone = fx.inv.library_icon("a.lib").unwrap();
        fx.inv = inventory(&[("d.one", ""), ("a.one", "")]);
        let missing = base.from_library(gone, to).unwrap();
        let r = fx.check(&missing).unwrap_err();
        assert!(
            matches!(r.violations(), [Violation::NotInstalled(_)]),
            "{r}"
        );
    }

    #[test]
    fn all_violations_come_back_not_the_first() {
        let fx = basic();
        let base = fx.session.base();
        let to = crate::edit::Place {
            container: crate::edit::Container::Page(base.pages()[0].key()),
            index: 0,
        };
        let hidden = fx.inv.library_icon("a.hid").unwrap();
        let ghost = {
            let mut i = fx.inv.library_icon("a.lib").unwrap();
            i.id = ItemId::Display(DisplayId::parse("a.ghost").unwrap());
            i.raw = RawDict::new({
                let mut d = plist::Dictionary::new();
                d.insert("displayIdentifier".into(), "a.ghost".into());
                d
            });
            i
        };
        let t = base
            .from_library(hidden, to)
            .unwrap()
            .from_library(ghost, to)
            .unwrap();
        let r = fx.check(&t).unwrap_err();
        assert_eq!(r.violations().len(), 2, "{r}");
    }

    #[test]
    fn messages_never_carry_raw_text() {
        let evil = "evil\"\n\u{202e}com.example.secret";
        let v = [
            Violation::NotInstalled(DisplayId::parse(evil).unwrap()),
            Violation::HelperPlaced(DisplayId::parse(evil).unwrap()),
            Violation::WebItemRemoved(ItemId::Display(DisplayId::parse(evil).unwrap())),
        ];
        let r = Rejection(v.to_vec());
        for text in [
            r.to_string(),
            format!("{r:?}"),
            format!("{:?}", r.violations()),
        ] {
            assert!(!text.contains('\n'), "{text}");
            assert!(!text.contains('\u{202e}'), "{text}");
            assert!(!text.contains("evil\""), "{text}");
        }
    }

    #[test]
    fn a_cached_validator_gives_the_same_answer() {
        let fx = basic();
        let cx = WriteContext {
            source: Source {
                udid: &fx.udid,
                reply: &fx.reply,
                layout: fx.session.base(),
            },
            inventory: &fx.inv,
            grid: &fx.grid,
            flags: &fx.flags,
        };
        let mut v = Validator::new(cx);
        let a = v.validate(fx.session.base()).unwrap();
        let b = v.validate(fx.session.base()).unwrap();
        assert_eq!(a.warnings(), b.warnings());
        assert_eq!(a.on_screen, b.on_screen);
        assert_eq!(v.cache.len(), 1);
    }
}
