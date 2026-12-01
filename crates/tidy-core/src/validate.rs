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
//! Messages never carry raw app names or ids (G17). [`Violation`] `Display` prints ids through
//! [`shown`], for the user. Its `Debug` and [`Rejection`]'s show no id at all: the id types print
//! their length only.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use plist::{Dictionary, Value};

use crate::device::Udid;
use crate::id::{Cell, DisplayId, FolderKey, ItemId, PageKey};
use crate::inventory::{InstalledApp, Inventory, InventoryStamp};
use crate::item::{
    DockTile, Folder, FolderName, Icon, IconKind, Tile, WidgetBody, icon_display_id,
};
use crate::layout::{Grid, GridSource, Layout, Page, Pins, ReadOnly};
use crate::payload::{KeepRule, wire_folder, wire_icon, wire_widget};
use crate::place::{Footing, Rule, cells_by, place_page, placement_provable};
use crate::raw::{RawDict, RawReply};
use crate::selfcheck::{Keep, Seen, Site, Unkept, is_folder, is_widget_like, repeated_ids};
use crate::session::Session;
use crate::untrusted::shown;
use crate::wire::{Budget, IgnoredHidden, StateForm, WebItemRemoval, WireFlags, WriteLimits};

/// The read a plan was made from: the bytes of one reply and their decode, bound together.
///
/// [`Source::of`] is the only constructor. It takes both from one [`Session`], which sets them
/// together on every read, so a source can never pair a layout with another read's bytes. A
/// locked page goes back out of these bytes (G3).
#[derive(Clone, Copy)]
pub struct Source<'a> {
    udid: &'a Udid,
    reply: &'a RawReply,
    layout: &'a Layout,
}

impl<'a> Source<'a> {
    /// The last read of `session` (its base), from the phone `udid`.
    pub fn of(udid: &'a Udid, session: &'a Session) -> Self {
        Self {
            udid,
            reply: session.base_reply(),
            layout: session.base(),
        }
    }

    pub fn udid(&self) -> &'a Udid {
        self.udid
    }

    /// The bytes of the read.
    pub fn reply(&self) -> &'a RawReply {
        self.reply
    }

    /// The decode of [`Source::reply`].
    pub fn layout(&self) -> &'a Layout {
        self.layout
    }
}

/// Counts and sizes only: a layout holds app names and ids, and a UDID names a phone (G17).
impl fmt::Debug for Source<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Source {{ reply: {} bytes, pages: {} }}",
            self.reply.bytes().len(),
            self.layout.pages().len()
        )
    }
}

/// What a write is checked against (O§4).
#[derive(Clone, Copy)]
pub struct WriteContext<'a> {
    pub source: Source<'a>,
    /// Fresh, with placeholders (P3, P4).
    pub inventory: &'a Inventory,
    /// The phone's grid now. Metrics may differ from the one the session decoded with. For a
    /// phone this is [`Device::read_grid`](crate::Device::read_grid) of a fresh read; when that
    /// fails, there is no write. [`Grid::default`] is for the sim and the demo, and validation
    /// then warns [`Warning::GridFromDefaults`].
    pub grid: &'a Grid,
    pub flags: &'a WireFlags,
}

/// Counts and sizes only (G17).
impl fmt::Debug for WriteContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "WriteContext {{ source: {:?}, inventory: {} apps, grid: {}x{} }}",
            self.source,
            self.inventory.len(),
            self.grid.cols,
            self.grid.rows,
        )
    }
}

/// A reason to refuse a write. `Display` and `Debug` (derived) show no id: `Display` puts `<id>`
/// in its place, and every id type prints its kind and length only (G17). [`Violation::reveal`]
/// names the item, for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// An app on the screen is hidden or on the helper list (P11). SpringBoard drops it.
    HelperPlaced(DisplayId),
    /// An app on the screen, new or already there, is not an installed User or System app
    /// (P4): it was removed after the read, or never was one. SpringBoard drops it.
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
    /// The folder has more pages than the fresh grid's
    /// [`folder_max_pages`](crate::Grid::folder_max_pages) (the phone's
    /// `homeScreenIconFolderMaxPages`).
    FolderTooManyPages {
        folder: FolderKey,
        found: usize,
        max: u16,
    },
    /// The page does not place provably (K8): the two placement rules tidy knows, first fit
    /// with back-fill ([`place_page`]) and the order-preserving rule a read implies, disagree,
    /// or the page holds a widget beside any other item, which SpringBoard may move (P25). Which
    /// rule the phone uses is inferred, not known `[inf]` (P16), so the page is refused instead
    /// of guessed.
    PlacementUnknown(PageKey),
    /// The id would be an item more than once, even if the source read already had it so.
    /// SpringBoard keeps one and drops the others, maybe the one on a locked page.
    DuplicateId(DisplayId),
    /// A locked page holds an item SpringBoard changes or drops when it is written back as read
    /// (any [`KeepRule`]): a folder with `iconType` (P5), a nested folder or one with an empty
    /// page, a widget in a folder, a configured widget with no `uniqueIdentifier` (P12), an item
    /// with no id, an app that is not installed. Tidy cannot change a locked page, so no write is
    /// possible (G3).
    LockedPageUnsendable(PageKey),
    /// An item would go out in a form SpringBoard changes or drops (see [`KeepRule`]): no id,
    /// a folder with an `iconType`, a widget with a malformed `uniqueIdentifier`, and so on.
    NotKept {
        item: ItemId,
        rule: KeepRule,
    },
    /// An item tidy does not model (opaque) is missing, changed, or not on its page and cell of
    /// the source read. It must stay byte for byte where it was.
    OpaqueMoved(ItemId),
    /// An app new to the screen is not in the form the App Library gives for it (P9).
    LibraryIconMismatch(DisplayId),
    /// `IgnoredHidden::Exclude` would leave hidden apps off the screen and out of `ignored`.
    /// Whether SpringBoard then puts them on a page is not known (C1, OQ5), so the write is
    /// refused: every installed app must be on the screen or in `ignored`.
    HiddenAppsUnlisted(usize),
    /// One item alone is over the write limit ([`WriteLimits`]): a folder renamed to a name
    /// longer than a request can be.
    OverWriteLimit(ItemId),
}

/// Whether a message names the ids it is about.
#[derive(Clone, Copy)]
enum Ids {
    /// Fixed text in place of an id: `Display` (G17).
    Hidden,
    /// The id quoted and escaped ([`shown`]): only by `reveal`, for the user.
    Revealed,
}

fn id_text(id: &DisplayId, ids: Ids, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match ids {
        Ids::Hidden => f.write_str("<id>"),
        Ids::Revealed => write!(f, "{}", shown(id.reveal())),
    }
}

fn item_text(id: &ItemId, ids: Ids, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match id {
        ItemId::Display(d) => id_text(d, ids, f),
        ItemId::Folder(k) => write!(f, "folder #{}", k.get()),
        ItemId::Anon(_) => f.write_str("an item with no id"),
    }
}

/// `Display` is fixed text and numbers: an id shows as `<id>` (G17). [`Violation::reveal`] names
/// the ids, for the user.
impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write(Ids::Hidden, f)
    }
}

/// A [`Violation`] or a [`Rejection`] with its ids named. Made by `reveal`.
#[derive(Clone, Copy)]
pub struct Revealed<'a, T>(&'a T);

impl fmt::Display for Revealed<'_, Violation> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.write(Ids::Revealed, f)
    }
}

impl fmt::Display for Revealed<'_, Rejection> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.write(Ids::Revealed, f)
    }
}

impl Violation {
    /// The message with each id quoted and escaped, for the user who asked for the write. Not
    /// for a log.
    pub fn reveal(&self) -> Revealed<'_, Self> {
        Revealed(self)
    }

    fn write(&self, ids: Ids, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnly(why) => write!(f, "the layout is view-only ({why:?})"),
            Self::SourceUnusable => f.write_str("the source read does not match its layout"),
            Self::PageLocked(k) => write!(f, "locked page #{} would change (P37)", k.get()),
            Self::WebItemRemoved(id) => {
                f.write_str("web item ")?;
                item_text(id, ids, f)?;
                f.write_str(" would leave the screen (P10)")
            }
            Self::HelperPlaced(id) => {
                f.write_str("hidden helper ")?;
                id_text(id, ids, f)?;
                f.write_str(" cannot be put on a page (P11)")
            }
            Self::NotInstalled(id) => {
                f.write_str("app ")?;
                id_text(id, ids, f)?;
                f.write_str(" is not installed (P4)")
            }
            Self::ItemCreated(id) => {
                f.write_str("new item ")?;
                item_text(id, ids, f)?;
                f.write_str(" is not an app from the App Library")
            }
            Self::WidgetCreated(id) => {
                f.write_str("widget ")?;
                item_text(id, ids, f)?;
                f.write_str(" would be created (P6)")
            }
            Self::PinNotPinnable(id) => {
                f.write_str("cannot pin ")?;
                item_text(id, ids, f)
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
            Self::FolderTooManyPages { folder, found, max } => write!(
                f,
                "folder #{} has {found} pages, the grid allows {max}",
                folder.get()
            ),
            Self::PlacementUnknown(k) => write!(
                f,
                "page #{}: tidy cannot tell where the phone puts its tiles (P16)",
                k.get()
            ),
            Self::DuplicateId(id) => {
                id_text(id, ids, f)?;
                f.write_str(" would be on the screen twice")
            }
            Self::LockedPageUnsendable(k) => write!(
                f,
                "locked page #{} holds an item a write would change or drop (G3)",
                k.get()
            ),
            Self::OpaqueMoved(id) => {
                f.write_str("unmodeled item ")?;
                item_text(id, ids, f)?;
                f.write_str(" must stay where it is")
            }
            Self::OverWriteLimit(id) => {
                item_text(id, ids, f)?;
                f.write_str(" is over the write limit")
            }
            Self::HiddenAppsUnlisted(n) => write!(
                f,
                "{n} hidden app(s) would be neither on the screen nor in `ignored` (C1)"
            ),
            Self::NotKept { item, rule } => {
                f.write_str("item ")?;
                item_text(item, ids, f)?;
                write!(f, " would not be kept as sent: {rule}")
            }
            Self::LibraryIconMismatch(id) => {
                f.write_str("app ")?;
                id_text(id, ids, f)?;
                f.write_str(" is not in its App Library form (P9)")
            }
        }
    }
}

/// One or more violations. The write does not happen. `Debug` shows no id (see [`Violation`]).
#[derive(Clone, Debug, PartialEq, Eq)]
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

/// Fixed text and numbers, as [`Violation`]'s `Display`. [`Rejection::reveal`] names the ids.
impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write(Ids::Hidden, f)
    }
}

impl Rejection {
    /// The message with each id quoted and escaped, for the user who asked for the write. Not
    /// for a log.
    pub fn reveal(&self) -> Revealed<'_, Self> {
        Revealed(self)
    }

    fn write(&self, ids: Ids, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "write refused, {} problem(s):", self.0.len())?;
        for v in &self.0 {
            f.write_str(" ")?;
            v.write(ids, f)?;
            f.write_str(";")?;
        }
        Ok(())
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
    /// The grid numbers are defaults: the phone's metrics were not read (spec §4). Only the sim
    /// and the demo validate so; a write to a phone takes its grid from the phone.
    GridFromDefaults,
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
        }
    }
}

impl fmt::Debug for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// What a write must keep exactly as the source read had it. Built once per [`Validator`].
#[derive(Default)]
pub(crate) struct SourceFixed {
    /// The raw items of each locked page, as the source sent them (G3).
    pub(crate) locked: HashMap<PageKey, Vec<Value>>,
    /// Each opaque item of an unlocked page, by page and anchor cell.
    pub(crate) opaque: HashMap<(PageKey, Cell), RawDict>,
    /// Ids of the web clips and web apps of the source read, at any place (P10): the only web
    /// items a write may carry.
    pub(crate) web: HashSet<String>,
}

/// A layout that passed [`validate`]. Private constructor: only `validate` makes one.
#[derive(Clone)]
pub struct Validated {
    target: Layout,
    udid: Udid,
    grid: Grid,
    flags: WireFlags,
    inventory: InventoryStamp,
    warnings: Vec<Warning>,
    /// Every id on the screen of the target that the inventory lists as a User or System app:
    /// each item counted by the id SpringBoard knows it by (`displayIdentifier`, else
    /// `bundleIdentifier`), web clips and web apps included, dock, pages, folders and locked
    /// pages. None of them may be in `ignored` (P2).
    pub(crate) on_screen: HashSet<String>,
    /// Apps on the target that are not on the source screen: they come from the App Library.
    pub(crate) new_apps: HashSet<ItemId>,
    /// Web items the target leaves off the screen, allowed by `WebItemRemoval::IgnoredList`.
    pub(crate) removed_web: Vec<DisplayId>,
    /// What the write must keep from the source read.
    pub(crate) fixed: Arc<SourceFixed>,
}

/// Counts only: the layout holds app names and ids, and a UDID names a phone (G17).
impl fmt::Debug for Validated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Validated {{ pages: {}, dock: {}, on_screen: {}, new_apps: {}, warnings: {} }}",
            self.target.pages().len(),
            self.target.dock().len(),
            self.on_screen.len(),
            self.new_apps.len(),
            self.warnings.len(),
        )
    }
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

fn str_at<'a>(d: &'a Dictionary, key: &str) -> Option<&'a str> {
    d.get(key).and_then(Value::as_string)
}

/// The id SpringBoard knows an item by: a bare string is its own id, a dictionary has its
/// `displayIdentifier`, else its `bundleIdentifier`. A folder has none.
fn raw_item_id(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s),
        Value::Dictionary(d) if !is_folder(d) => {
            str_at(d, "displayIdentifier").or_else(|| str_at(d, "bundleIdentifier"))
        }
        _ => None,
    }
}

/// Count the item ids of a dock, page or folder list, folder children included.
fn count_item_ids(items: &[Value], out: &mut HashMap<String, usize>) {
    let mut work: Vec<&Value> = items.iter().collect();
    while let Some(v) = work.pop() {
        if let Value::Dictionary(d) = v
            && is_folder(d)
        {
            if let Some(Value::Array(pages)) = d.get("iconLists") {
                for p in pages.iter().filter_map(Value::as_array) {
                    work.extend(p);
                }
            }
            continue;
        }
        if let Some(id) = raw_item_id(v) {
            *out.entry(id.to_owned()).or_default() += 1;
        }
    }
}

/// Ids of the web clips and web apps in raw items, folders searched: an item with
/// `webClipURL`, or with a `displayIdentifier` that is not its `bundleIdentifier` (P7, P8).
fn raw_web_ids(items: &[Value], out: &mut HashSet<String>) {
    for v in items {
        let Value::Dictionary(d) = v else { continue };
        if is_folder(d) {
            for page in d
                .get("iconLists")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                raw_web_ids(page.as_array().map_or(&[], Vec::as_slice), out);
            }
            continue;
        }
        let display = str_at(d, "displayIdentifier");
        let bundle = str_at(d, "bundleIdentifier");
        let web = d.contains_key("webClipURL")
            || matches!((display, bundle), (Some(a), Some(b)) if a != b);
        if web
            && !is_widget_like(d)
            && let Some(id) = display.or(bundle)
        {
            out.insert(id.to_owned());
        }
    }
}

/// The cells of a page under the rule a read implies: pinned tiles first, then each other tile,
/// in `order`, at the first free spot at or after the one before it. A pin moves that point
/// forward. `None` when a tile has no footprint, two pins overlap or a tile finds no spot.
///
/// This is the rule of the fake SpringBoard, and a read lists tiles in screen order, which fits
/// it. A phone has not confirmed it `[inf]`.
pub(crate) fn phone_cells(
    grid: &Grid,
    tiles: &[Tile],
    pins: &Pins,
    order: &[usize],
) -> Option<Vec<Cell>> {
    let shapes = order
        .iter()
        .map(|&i| tiles.get(i)?.shape())
        .collect::<Option<Vec<_>>>()?;
    let pinned: Vec<Option<Cell>> = order.iter().map(|&i| pins.get(&tiles[i].id())).collect();
    let sent = cells_by(&grid.footprints(), &shapes, &pinned, Rule::InOrder)?;
    let mut cells: Vec<Option<Cell>> = vec![None; tiles.len()];
    for (&i, cell) in order.iter().zip(sent) {
        cells[i] = Some(cell);
    }
    cells.into_iter().collect()
}

/// The order the tiles of a page go out in: by cell for a page with pins (P19), else as they
/// are. Validation makes sure [`place_page`] and [`phone_cells`] agree on the cells.
pub(crate) fn page_order(
    grid: &Grid,
    tiles: &[Tile],
    pins: &Pins,
) -> Result<Vec<usize>, crate::place::PlaceError> {
    let cells = place_page(grid, tiles, pins)?;
    Ok(sorted_order(&cells, pins))
}

// ---- per-page facts -------------------------------------------------------------------------

/// What one page (or the dock) contributes. Depends only on the page and the context, so it is
/// cached by page pointer.
#[derive(Default)]
struct Facts {
    violations: Vec<Violation>,
    new_apps: Vec<ItemId>,
    web: Vec<ItemId>,
    stacks: Vec<ItemId>,
    pinned: bool,
    /// Item ids of the page, for the duplicate check.
    ids: Vec<String>,
    /// Ids of the icons of the page, as the [`Keep`] walk classifies them: the only items that
    /// cover an installed app. Never a widget's or a folder's.
    icons: Vec<String>,
    /// Widget settings ids of the page (K6) and the widget of each, for the repeat check.
    settings: Vec<(String, ItemId)>,
    /// Source opaque items this page keeps in place, by cell.
    opaque_kept: Vec<Cell>,
}

/// Validates layouts against one [`WriteContext`]. Keeps per-page results between calls.
pub struct Validator<'a> {
    cx: WriteContext<'a>,
    source_ids: HashSet<ItemId>,
    source_web: Vec<ItemId>,
    source_ok: bool,
    fixed: Arc<SourceFixed>,
    /// Locked pages of the source that cannot go back out as read.
    unsendable: Vec<PageKey>,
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
        let mut web = HashSet::new();
        for list in source_lists(cx.source.reply) {
            raw_web_ids(list, &mut web);
        }
        // A locked page goes out as read, so it must already be in the form SpringBoard keeps,
        // placement (K8) included: no pins, its items in the order read.
        let keep = Keep {
            inv: cx.inventory,
            web: &web,
            grid: cx.grid,
        };
        let mut unsendable: Vec<PageKey> = locked
            .iter()
            .filter(|(_, items)| {
                let mut seen = Seen::default();
                items
                    .iter()
                    .any(|v| keep.item(v, Site::Page, &mut seen).is_err())
                    || keep.page(items, &Pins::default()).is_err()
                    || !repeated_ids(&seen.items).is_empty()
                    || !repeated_ids(&seen.settings).is_empty()
            })
            .map(|(k, _)| *k)
            .collect();
        unsendable.sort_unstable();
        let mut opaque = HashMap::new();
        for p in src.pages().iter().filter(|p| p.lock().is_none()) {
            let Ok(cells) = place_page(src.grid(), p.tiles(), p.pins()) else {
                continue;
            };
            for (t, cell) in p.tiles().iter().zip(cells) {
                if let Tile::Opaque(o) = t {
                    opaque.insert((p.key(), cell), o.raw().clone());
                }
            }
        }
        Self {
            cx,
            source_ids,
            source_web,
            source_ok,
            fixed: Arc::new(SourceFixed {
                locked,
                opaque,
                web,
            }),
            unsendable,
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
        if target.pages().len() > usize::from(grid.page_cap()) {
            out.push(Violation::TooManyPages {
                found: target.pages().len(),
                max: grid.page_cap(),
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
        Self::check_duplicates(&agg, &mut out);
        self.check_opaque_kept(target, &all, &mut out);
        let removed_web = self.check_web_items(&agg, &mut out);
        self.check_pins(&agg, &mut out);
        self.check_list_form(&agg, &removed_web, &mut out);
        self.check_hidden(&agg, &mut out);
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
        out.extend(
            self.unsendable
                .iter()
                .copied()
                .map(Violation::LockedPageUnsendable),
        );
    }

    /// No id may be an item more than once (K3), whatever the source read had, and no widget
    /// settings id may be used twice (K6).
    fn check_duplicates(agg: &Aggregate, out: &mut Vec<Violation>) {
        let mut settings = HashSet::new();
        for (u, item) in &agg.settings {
            if !settings.insert(u.as_str()) {
                out.push(Violation::NotKept {
                    item: item.clone(),
                    rule: KeepRule::WidgetId,
                });
            }
        }
        let ids: Vec<&str> = agg.ids.iter().map(String::as_str).collect();
        let mut dup = repeated_ids(&ids);
        dup.sort_unstable();
        out.extend(
            dup.into_iter()
                .filter_map(|id| DisplayId::parse(id).ok())
                .map(Violation::DuplicateId),
        );
    }

    /// Every opaque item of the source is on the page of the same key, at the same cell, as
    /// read. A page that keeps one notes its cell in its facts.
    fn check_opaque_kept(&self, target: &Layout, all: &[Arc<Facts>], out: &mut Vec<Violation>) {
        let kept: HashSet<(PageKey, Cell)> = target
            .pages()
            .iter()
            .zip(all)
            .flat_map(|(p, f)| f.opaque_kept.iter().map(move |c| (p.key(), *c)))
            .collect();
        let mut lost: Vec<ItemId> = self
            .fixed
            .opaque
            .iter()
            .filter(|(at, _)| !kept.contains(at))
            .map(|(_, raw)| {
                crate::item::widget_display_id(raw)
                    .map_or_else(|| crate::item::anon_id(raw), ItemId::Display)
            })
            .collect();
        lost.sort();
        for id in lost {
            let v = Violation::OpaqueMoved(id);
            if !out.contains(&v) {
                out.push(v);
            }
        }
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
            // A locked page is not placed or pinned. Its apps and ids come from the raw items,
            // because the model dropped part of it.
            if let Some(raw) = self.fixed.locked.get(&page.key()) {
                f.ids.clear();
                let mut counts = HashMap::new();
                count_item_ids(raw, &mut counts);
                for (id, n) in counts {
                    f.ids.extend(std::iter::repeat_n(id, n));
                }
                // A locked page that breaks a rule is refused on its own (unsendable).
                let mut seen = Seen::default();
                for v in raw {
                    let _ = self.keep().item(v, Site::Page, &mut seen);
                }
                f.icons.extend(seen.icons.iter().map(|id| (*id).to_owned()));
            }
            return f;
        }
        for t in page.tiles() {
            self.keep_tile(t, &mut f);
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
        let Ok(cells) = place_page(grid, page.tiles(), page.pins()) else {
            f.violations.push(Violation::PageOverflow(page.key()));
            return f;
        };
        let order = sorted_order(&cells, page.pins());
        let footings: Vec<Footing> = order
            .iter()
            .map(|&i| {
                let t = &page.tiles()[i];
                Footing {
                    shape: t.shape(),
                    widget: matches!(t, Tile::Widget(_) | Tile::Opaque(_)),
                    pin: page.pins().get(&t.id()),
                }
            })
            .collect();
        match phone_cells(grid, page.tiles(), page.pins(), &order) {
            None => f.violations.push(Violation::PageOverflow(page.key())),
            Some(phone) if phone != cells || !placement_provable(grid, &footings) => {
                f.violations.push(Violation::PlacementUnknown(page.key()));
            }
            Some(_) => {}
        }
        for (t, cell) in page.tiles().iter().zip(&cells) {
            if let Tile::Opaque(o) = t {
                let at = (page.key(), *cell);
                if self.fixed.opaque.get(&at).is_some_and(|r| r == o.raw()) {
                    f.opaque_kept.push(*cell);
                } else {
                    f.violations.push(Violation::OpaqueMoved(o.id().clone()));
                }
            }
        }
        f
    }

    fn dock_facts(&self, target: &Layout) -> Facts {
        let mut f = Facts::default();
        for t in target.dock() {
            walk_dock(t, &mut |n| self.node(n, &mut f));
            let built;
            let (wire, id) = match t {
                DockTile::Icon(i) => {
                    built = wire_icon(i, self.cx.flags.date_precision);
                    (&built, i.id.clone())
                }
                DockTile::Folder(fo) => {
                    let Some(b) = self.wire_folder(fo) else {
                        f.violations.push(Violation::OverWriteLimit(fo.id()));
                        continue;
                    };
                    built = b;
                    (&built, fo.id())
                }
            };
            let mut seen = Seen::default();
            Self::kept(self.keep().dict(wire, Site::Dock, &mut seen), id, &mut f);
            f.icons.extend(seen.icons.iter().map(|id| (*id).to_owned()));
        }
        f
    }

    fn keep(&self) -> Keep<'_> {
        Keep {
            inv: self.cx.inventory,
            web: &self.fixed.web,
            grid: self.cx.grid,
        }
    }

    /// The folder as it goes out, or `None` when its name alone is over the write limit. The
    /// name is charged before the folder is built, as the encoder does: a rename can make it
    /// any size.
    fn wire_folder(&self, fo: &Folder) -> Option<Dictionary> {
        if let FolderName::Custom(name) = fo.name() {
            Budget::new(&WriteLimits::default())
                .text(name.as_str())
                .ok()?;
        }
        let precision = self.cx.flags.date_precision;
        let lists = fo
            .pages()
            .iter()
            .map(|p| {
                Value::Array(
                    p.icons()
                        .map(|i| Value::Dictionary(wire_icon(i, precision)))
                        .collect(),
                )
            })
            .collect();
        Some(wire_folder(fo, Value::Array(lists)))
    }

    /// The [`Keep`] rules on a tile of an unlocked page, in the form it goes out in.
    fn keep_tile(&self, t: &Tile, f: &mut Facts) {
        let built;
        let wire = match t {
            Tile::Icon(i) => {
                built = wire_icon(i, self.cx.flags.date_precision);
                &built
            }
            Tile::Opaque(o) => o.raw().as_dictionary(),
            Tile::Widget(w) => {
                built = wire_widget(w);
                &built
            }
            Tile::Folder(fo) => {
                let Some(b) = self.wire_folder(fo) else {
                    f.violations.push(Violation::OverWriteLimit(fo.id()));
                    return;
                };
                built = b;
                &built
            }
        };
        let mut seen = Seen::default();
        Self::kept(self.keep().dict(wire, Site::Page, &mut seen), t.id(), f);
        f.settings
            .extend(seen.settings.iter().map(|u| ((*u).to_owned(), t.id())));
        f.icons.extend(seen.icons.iter().map(|id| (*id).to_owned()));
    }

    /// A broken [`Keep`] rule as a violation. An app that is not installed or is a helper gets
    /// the violation that names it.
    fn kept(r: Result<(), Unkept<'_>>, item: ItemId, f: &mut Facts) {
        let Err(u) = r else { return };
        let id = u.id.and_then(|s| DisplayId::parse(s).ok());
        f.violations.push(match (u.rule, id) {
            (KeepRule::NotInstalled, Some(id)) => Violation::NotInstalled(id),
            (KeepRule::Helper, Some(id)) => Violation::HelperPlaced(id),
            (rule, _) => Violation::NotKept { item, rule },
        });
    }

    fn node(&self, n: Node<'_>, f: &mut Facts) {
        match n {
            Node::Icon(i) => self.icon(i, f),
            Node::Folder(fo) => {
                // A folder has no id of its own on the wire.
                let grid = self.cx.grid;
                let max = usize::from(grid.folder_page_slots);
                if fo.pages().iter().any(|p| p.len() > max) {
                    f.violations.push(Violation::FolderPageOverflow(fo.key()));
                }
                if fo.pages().len() > usize::from(grid.folder_max_pages) {
                    f.violations.push(Violation::FolderTooManyPages {
                        folder: fo.key(),
                        found: fo.pages().len(),
                        max: grid.folder_max_pages,
                    });
                }
            }
            Node::Other(t) => {
                let raw = match t {
                    Tile::Widget(w) => Some(w.raw()),
                    Tile::Opaque(o) => Some(o.raw()),
                    _ => None,
                };
                if let Some(id) = raw.and_then(|r| {
                    r.get_str("displayIdentifier")
                        .or_else(|| r.get_str("bundleIdentifier"))
                }) {
                    f.ids.push(id.to_owned());
                }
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
        if let Some(id) = i
            .raw
            .get_str("displayIdentifier")
            .or_else(|| i.raw.get_str("bundleIdentifier"))
        {
            f.ids.push(id.to_owned());
        }
        match &i.kind {
            IconKind::App { .. } | IconKind::Offloaded => {
                let Some(id) = app_id(i) else { return };
                // Whether the app is installed, and not a helper, is a Keep rule (K4): it holds
                // for every app, new or not.
                if new {
                    f.new_apps.push(i.id.clone());
                    let inv = self.cx.inventory;
                    if inv
                        .get(id.as_str())
                        .is_some_and(InstalledApp::is_home_eligible)
                        && inv.library_raw(id.as_str()).as_ref() != Some(&i.raw)
                    {
                        f.violations
                            .push(Violation::LibraryIconMismatch(id.clone()));
                    }
                }
                let _ = id;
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
        let on_screen = agg.on_screen();
        let include_hidden = self.cx.flags.ignored_hidden == IgnoredHidden::Include;
        let off_screen = self
            .cx
            .inventory
            .home_eligible(include_hidden)
            .any(|a| !on_screen.contains(a.bundle.as_str()));
        if off_screen || agg.pinned || !removed_web.is_empty() {
            out.push(Violation::ListFormUnsafe);
        }
    }

    /// With `IgnoredHidden::Exclude`, a hidden app off the screen would be in neither list.
    fn check_hidden(&self, agg: &Aggregate, out: &mut Vec<Violation>) {
        if self.cx.flags.ignored_hidden == IgnoredHidden::Include
            || self.cx.flags.state_form == StateForm::List
        {
            return;
        }
        let on_screen = agg.on_screen();
        let unlisted = self
            .cx
            .inventory
            .home_eligible(true)
            .filter(|a| a.hidden && !on_screen.contains(a.bundle.as_str()))
            .count();
        if unlisted > 0 {
            out.push(Violation::HiddenAppsUnlisted(unlisted));
        }
    }

    fn finish(&self, target: &Layout, agg: Aggregate, removed_web: Vec<DisplayId>) -> Validated {
        let inv = self.cx.inventory;
        let on_screen: HashSet<String> = agg
            .on_screen()
            .into_iter()
            .filter(|id| inv.get(id).is_some_and(InstalledApp::is_home_eligible))
            .map(str::to_owned)
            .collect();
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
        Validated {
            target: target.clone(),
            udid: self.cx.source.udid.clone(),
            grid: self.cx.grid.clone(),
            flags: *self.cx.flags,
            inventory: inv.stamp(),
            warnings,
            on_screen,
            new_apps: agg.new_apps.into_iter().collect(),
            removed_web,
            fixed: self.fixed.clone(),
        }
    }
}

/// The dock list and every page list of a reply, empty pages included.
fn source_lists(reply: &RawReply) -> Vec<&[Value]> {
    let (dock, lists): (Option<&Value>, &[Value]) = match reply.value() {
        Value::Array(a) => (a.first(), a.get(1..).unwrap_or_default()),
        Value::Dictionary(d) => (
            d.get("buttonBar"),
            d.get("iconLists")
                .and_then(Value::as_array)
                .map_or(&[], Vec::as_slice),
        ),
        _ => (None, &[]),
    };
    dock.into_iter()
        .chain(lists)
        .filter_map(|v| v.as_array().map(Vec::as_slice))
        .collect()
}

/// Tile indexes in cell order. Without pins that is the tile order.
fn sorted_order(cells: &[Cell], pins: &Pins) -> Vec<usize> {
    let mut order: Vec<usize> = (0..cells.len()).collect();
    if !pins.is_empty() {
        order.sort_by_key(|&i| cells[i]);
    }
    order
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
    ids: Vec<String>,
    icons: Vec<String>,
    settings: Vec<(String, ItemId)>,
    new_apps: Vec<ItemId>,
    web: HashSet<ItemId>,
    stacks: Vec<ItemId>,
    pinned: bool,
}

impl Aggregate {
    /// Every icon on the screen, by the id SpringBoard knows it by (`displayIdentifier`, else
    /// `bundleIdentifier`): apps, offloaded apps, web clips and web apps, locked pages included.
    /// These are the items that cover an installed app; a widget or a folder never does (K3). A
    /// web app's `bundleIdentifier` names its owner app, which is not on the screen by it.
    fn on_screen(&self) -> HashSet<&str> {
        self.icons.iter().map(String::as_str).collect()
    }

    fn add(&mut self, f: &Facts) {
        self.ids.extend(f.ids.iter().cloned());
        self.icons.extend(f.icons.iter().cloned());
        self.settings.extend(f.settings.iter().cloned());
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

    /// G17: the `Debug` of every type that carries an app id shows none of it, nor does the
    /// `Display` of a violation. `reveal` names the item for the user, escaped (see [`shown`]).
    #[test]
    fn debug_never_prints_a_bundle_id() {
        use crate::change::Conflict;
        use crate::compare::{Tolerance, WriteFacts};
        use crate::decode::DecodeNote;
        use crate::edit::EditError;
        use crate::id::{BundleId, ItemId};
        use crate::layout::LayoutError;
        use crate::payload::KeepRule;
        use crate::place::PlaceError;
        use crate::selfcheck::Unkept;

        const SECRET: &str = "com.example.secretapp";
        let bundle = BundleId::parse(SECRET).unwrap();
        let display = DisplayId::parse(SECRET).unwrap();
        let item = ItemId::Display(display.clone());
        let violations = vec![
            Violation::WebItemRemoved(item.clone()),
            Violation::HelperPlaced(display.clone()),
            Violation::NotInstalled(display.clone()),
            Violation::ItemCreated(item.clone()),
            Violation::WidgetCreated(item.clone()),
            Violation::PinNotPinnable(item.clone()),
            Violation::DuplicateId(display.clone()),
            Violation::NotKept {
                item: item.clone(),
                rule: KeepRule::DuplicateId,
            },
            Violation::OpaqueMoved(item.clone()),
            Violation::LibraryIconMismatch(display.clone()),
            Violation::OverWriteLimit(item.clone()),
        ];
        let mut shown = vec![
            format!("{bundle:?}"),
            format!("{display:?}"),
            format!("{item:?}"),
            format!("{:?}", Rejection(violations.clone())),
            format!("{:?}", HelperList::new([bundle.clone()])),
            format!(
                "{:?}",
                Unkept {
                    rule: KeepRule::DuplicateId,
                    id: Some(SECRET),
                }
            ),
            format!("{:?}", LayoutError::DuplicateId(item.clone())),
            format!("{}", LayoutError::DuplicateId(item.clone())),
            format!("{:?}", EditError::NoSuchItem(item.clone())),
            format!("{}", EditError::NoSuchItem(item.clone())),
            format!("{:?}", PlaceError::PinNotOnPage(item.clone())),
            format!("{:?}", DecodeNote::DuplicateId(display.clone())),
            format!("{:?}", Tolerance::WebClipsAdded(vec![display.clone()])),
            format!("{:?}", WriteFacts::new([bundle.clone()], [])),
            format!(
                "{:?}",
                Warning::StackSelectionMayReset {
                    stacks: vec![item.clone()]
                }
            ),
            format!(
                "{:?}",
                Conflict {
                    lost: crate::change::Lost::Change(crate::change::Change::Removed {
                        item: item.clone(),
                        kind: crate::change::ItemKind::App,
                        from: crate::edit::Place {
                            container: crate::edit::Container::Dock,
                            index: 0,
                        },
                    }),
                    reason: crate::change::ConflictReason::GridChanged,
                }
            ),
        ];
        shown.extend(violations.iter().map(|v| format!("{v:?}")));
        for text in &shown {
            assert!(!text.contains("secretapp"), "{text}");
        }
        // `Display` names no app; `reveal` names it for the user.
        let v = Violation::NotInstalled(display);
        assert!(!v.to_string().contains(SECRET), "{v}");
        assert!(v.reveal().to_string().contains(SECRET));
        let r = Rejection(vec![v]);
        assert!(!r.to_string().contains(SECRET), "{r}");
        assert!(r.reveal().to_string().contains(SECRET));
    }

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
        RawReply::parse(crate::raw::xml_body_to_binary(&body)).unwrap()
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
        let raw = crate::raw::RawMessage::parse(xml(&format!(
            "<dict><key>Status</key><string>Complete</string>\
             <key>LookupResult</key><dict>{entries}</dict></dict>"
        )))
        .unwrap();
        decode_inventory(
            &RawInventory::new(raw.clone(), &raw).unwrap(),
            &HelperList::default(),
        )
        .unwrap()
    }

    const HIDDEN: &str = "<key>SBAppTags</key><array><string>hidden</string></array>";

    struct Fixture {
        udid: Udid,
        session: Session,
        inv: Inventory,
        grid: Grid,
        flags: WireFlags,
    }

    impl Fixture {
        fn new(reply: &RawReply, inv: Inventory) -> Self {
            let session = Session::read(reply, Arc::new(Grid::default()), &crate::Looks::new())
                .unwrap()
                .0;
            Self {
                udid: Udid::parse("00000000-0000000000000000").unwrap(),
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
                    source: Source::of(&self.udid, &self.session),
                    inventory: &self.inv,
                    grid: &self.grid,
                    flags: &self.flags,
                },
            )
        }
    }

    fn basic() -> Fixture {
        Fixture::new(
            &state(&["d.one"], &[&["a.one", "a.two", "a.three"]]),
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

        // An id the inventory lacks: the icon is real data, the app is gone. The apps of the
        // source that the inventory lost are refused too (K4): SpringBoard drops them.
        let gone = fx.inv.library_icon("a.lib").unwrap();
        fx.inv = inventory(&[("d.one", ""), ("a.one", "")]);
        let missing = base.from_library(gone, to).unwrap();
        let r = fx.check(&missing).unwrap_err();
        let mut ids: Vec<&str> = r
            .violations()
            .iter()
            .map(|v| match v {
                Violation::NotInstalled(id) => id.as_str(),
                other => panic!("{other}"),
            })
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, ["a.lib", "a.three", "a.two"]);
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
    fn excluding_hidden_apps_from_ignored_is_refused() {
        let mut fx = basic();
        fx.flags.ignored_hidden = IgnoredHidden::Exclude;
        let r = fx.check(fx.session.base()).unwrap_err();
        assert_eq!(r.violations(), [Violation::HiddenAppsUnlisted(1)]);
    }

    #[test]
    fn a_cached_validator_gives_the_same_answer() {
        let fx = basic();
        let cx = WriteContext {
            source: Source::of(&fx.udid, &fx.session),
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
