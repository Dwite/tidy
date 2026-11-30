//! `build_payload` (O§5): a [`Validated`] layout to the bytes of one `setIconState`.
//!
//! Steps:
//!
//! 1. Encode the dock and the pages. An item goes out as the phone sent it (P6, P13), except for
//!    the changes of spec §7.2: folders are rebuilt (P5), a configured single widget gets its
//!    `uniqueIdentifier` (P12), and an app from the App Library is made fresh (P9). Each item,
//!    every key the encoder adds and the `ignored` list are charged against the write limits
//!    (size, events, depth, dates) before they are copied.
//! 2. A page goes out in screen order (P19).
//! 3. `ignored` is every eligible app that is not on the screen (P2, P3).
//! 4. Check that `ignored` and the apps on the screen do not overlap.
//! 5. Pins: page ids and `listMetadata` that pin every item with an id of its own, on every
//!    page, at the cell it goes out on (spec §5.1, P18).
//! 6. Whole-second `iconModDate` on modeled icons only (see [`DatePrecision`]), the write
//!    limits, XML, frame, hash.
//! 7. The self-check: the framed bytes are parsed and decoded back with core's own decoder and
//!    compared with the target (see `selfcheck`). Any difference refuses the payload.
//!
//! A locked page goes out as the source sent it, item by item (G3). An opaque item, an unknown
//! icon and every key of a locked page keep their dates exactly.
//!
//! [`WirePayload`] has no other constructor, so every payload that exists passed the self-check.

use std::collections::HashSet;
use std::fmt;

use bytes::Bytes;
use plist::{Dictionary, Integer, Value};
use sha2::{Digest, Sha256};

use crate::id::{Cell, DisplayId, ItemId, PageKey};
use crate::inventory::{Inventory, InventoryStamp};
use crate::item::{DockTile, Folder, FolderName, Icon, IconKind, Tile, Widget, WidgetBody};
use crate::layout::Page;
use crate::place::{list_cells, place_page};
use crate::selfcheck::item_id;
use crate::validate::{Validated, page_order};
use crate::wire::{
    Budget, DatePrecision, FrameError, IgnoredHidden, StateForm, WriteLimits, frame_within,
    whole_second_date,
};

/// An uppercase UUID: the id of one page in `listUniqueIdentifiers` (spec §5.1).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PageUuid(String);

/// The text is not a UUID of 8-4-4-4-12 hex digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a UUID: expected 8-4-4-4-12 hex digits")]
pub struct BadPageUuid;

impl PageUuid {
    /// Parse a UUID. Letters are made uppercase.
    pub fn parse(s: &str) -> Result<Self, BadPageUuid> {
        let groups: Vec<&str> = s.split('-').collect();
        let ok = groups.len() == 5
            && groups
                .iter()
                .zip([8, 4, 4, 4, 12])
                .all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()));
        if ok {
            Ok(Self(s.to_ascii_uppercase()))
        } else {
            Err(BadPageUuid)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A payload could not be built. `Display` and `Debug` print fixed text: no ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PayloadError {
    /// The layout is view-only (G3). [`Validated`] cannot hold one, so this is a second guard.
    #[error("the layout is view-only")]
    ReadOnly,
    /// The inventory differs from the one [`validate`](crate::validate()) used. Validate again.
    #[error("the inventory changed since validation")]
    InventoryChanged,
    /// An app is both on the screen and in `ignored`. SpringBoard refuses that (P2).
    #[error("{0} app(s) are both on the screen and in `ignored`")]
    Overlap(usize),
    /// A new app is not in the inventory.
    #[error("a new app is not in the inventory")]
    NotInstalled,
    /// A page does not place on the grid.
    #[error("page #{} does not place on the grid", .0.get())]
    Placement(PageKey),
    /// The page id source gave the same id twice.
    #[error("two pages got the same page id")]
    DuplicatePageUuid,
    /// The list form carries no `ignored` and no pins, and every write pins (P18).
    /// [`validate`](crate::validate()) refuses it, so this is a second guard.
    #[error("the list form cannot carry `ignored` or pins")]
    ListFormUnsafe,
    /// A locked page has no raw items. [`Validated`] always has them.
    #[error("a locked page has no source items")]
    LockedPageMissing,
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// The bytes, decoded back, are not the target. Nothing was sent.
    #[error("self-check failed: {0}")]
    SelfCheck(#[from] SelfCheckError),
}

/// What the self-check found. Fixed text, no ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SelfCheckError {
    /// The frame length or the request around the icon state is wrong.
    #[error("the request frame is malformed")]
    Frame,
    /// The bytes do not parse within the write limits.
    #[error("the request does not parse within the write limits")]
    Unparseable,
    /// The icon state has a key or a form the flags do not call for.
    #[error("the icon state has the wrong shape")]
    Shape,
    /// The icon state decodes as view-only.
    #[error("the icon state decodes as view-only")]
    ReadOnly,
    #[error("the dock decodes to something else")]
    Dock,
    #[error("the page count differs, or a page is empty")]
    PageCount,
    #[error("page #{} decodes to other items or cells", .0.get())]
    Page(PageKey),
    #[error("locked page #{} is not as read", .0.get())]
    LockedPage(PageKey),
    /// An opaque item of the source is missing, changed or moved.
    #[error("an unmodeled item is not as read, or not in place")]
    Opaque,
    #[error("the pins of page #{} differ", .0.get())]
    Pins(PageKey),
    /// The ids on the wire are not the ids the target implies.
    #[error("the ids on the wire differ from the target")]
    WireIds,
    /// The icon state is not in the form SpringBoard keeps unchanged (see [`KeepRule`]).
    #[error("SpringBoard would change or drop part of the payload: {0}")]
    NotKept(KeepRule),
    /// An installed app is neither on the screen nor in `ignored`.
    #[error("an installed app is neither on the screen nor in `ignored`")]
    Uncovered,
    /// `ignored` names an app on the screen, a duplicate, or an id it should not.
    #[error("`ignored` is wrong")]
    Ignored,
}

/// A rule of the form SpringBoard keeps unchanged: an icon state that breaks one is changed by
/// the phone (an item, a page or a key dropped, an id reassigned), so tidy never sends it. The
/// rules and the pitfalls they guard are documented on `selfcheck::Keep`. Fixed text, no ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum KeepRule {
    /// K1: an item is not a dictionary. A bare string is refused too: it reads back as a
    /// dictionary.
    #[error("an item is not a dictionary")]
    ItemShape,
    /// K2: an item has no usable id, or an id key that is not a non-empty string (P7).
    #[error("an item has no usable id")]
    ItemId,
    /// K3: an id is an item more than once, anywhere in the state.
    #[error("an id is an item more than once")]
    DuplicateId,
    /// K3: a widget has the id of an installed app: an id names one kind of item.
    #[error("a widget has the id of an installed app")]
    IdKind,
    /// K4: an app is not an installed User or System app (P4).
    #[error("an app is not an installed User or System app")]
    NotInstalled,
    /// K4: a hidden or helper app is on the screen (P11).
    #[error("a hidden or helper app is on the screen")]
    Helper,
    /// K4: a web clip or web app the source read did not have (P10).
    #[error("a web item the source read did not have")]
    UnknownWebItem,
    /// K5: a folder carries `iconType` (P5).
    #[error("a folder carries `iconType`")]
    FolderIconType,
    /// K5: a folder is nested, has no pages, an empty or over-full page, or a page that is not a
    /// list (P16, P17).
    #[error("a folder is nested, or has a missing, empty or over-full page")]
    FolderShape,
    /// K6: a widget-like item is in a folder or in the dock.
    #[error("a widget is in a folder or in the dock")]
    WidgetPlace,
    /// K6: a widget-like item has no non-empty `displayIdentifier`, a stack element has no
    /// non-empty `uniqueIdentifier`, a single widget has a `uniqueIdentifier` that is not a
    /// non-empty string or that differs from its `userSelectedElementIdentifier` (P12), a
    /// selection names no settings id of the item, or a settings id is used twice.
    #[error("a widget has a missing, malformed or repeated id")]
    WidgetId,
    /// K6: an item core cannot model (`Opaque`) carries a key SpringBoard rewrites on a
    /// widget-like item ([`WIDGET_KEYS_REWRITTEN`](crate::item::WIDGET_KEYS_REWRITTEN)). It
    /// would read back without it, or with another value.
    #[error("an item tidy cannot model carries a key the phone rewrites")]
    OpaqueRewritten,
    /// K7: a page is empty, or the dock or the page count is over the cap (P15 to P17).
    #[error("a page is empty, or the dock or the page count is over the cap")]
    PageShape,
    /// K9: a date that a form on the write path (the XML text, a 100 ns tick, the phone's `f64`
    /// seconds) would not hold exactly: the phone would keep another date.
    #[error("a date would not survive the write exactly")]
    Date,
    /// K8: a page does not place provably: an item of unknown size, a list the two placement
    /// rules put on different cells or out of order, or a widget on a page with any other item,
    /// which SpringBoard may rearrange (P16, P19, P25).
    #[error("a page does not place provably on the grid")]
    Placement,
}

/// The bytes of one `setIconState`, and what the readback needs to know about them.
///
/// Only [`build_payload`] makes one, and only after the self-check passed.
#[derive(Clone)]
pub struct WirePayload {
    state: Value,
    framed: Bytes,
    hash: [u8; 32],
    ignored: Vec<DisplayId>,
    inventory: InventoryStamp,
    page_uuids: Vec<PageUuid>,
}

impl WirePayload {
    /// The icon state: `{buttonBar, iconLists, ignored[, listUniqueIdentifiers, listMetadata]}`.
    pub fn state(&self) -> &Value {
        &self.state
    }

    /// The request frame: 4 bytes big-endian length, then the XML request
    /// `{command: "setIconState", iconState}`. Dates are whole seconds.
    pub fn framed(&self) -> &Bytes {
        &self.framed
    }

    /// SHA-256 of [`WirePayload::framed`].
    pub fn hash(&self) -> &[u8; 32] {
        &self.hash
    }

    /// The `ignored` list, in the order sent (sorted).
    pub fn ignored(&self) -> &[DisplayId] {
        &self.ignored
    }

    /// The inventory read that built `ignored`.
    pub fn inventory_stamp(&self) -> InventoryStamp {
        self.inventory
    }

    /// The page ids sent, one per page, or empty when no page has a pin.
    pub fn page_uuids(&self) -> &[PageUuid] {
        &self.page_uuids
    }
}

/// Counts and sizes only: the state holds app names and ids (G17).
impl fmt::Debug for WirePayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "WirePayload {{ bytes: {}, ignored: {}, pages with ids: {} }}",
            self.framed.len(),
            self.ignored.len(),
            self.page_uuids.len(),
        )
    }
}

/// Build the payload for `v` (O§5).
///
/// `inv` must be the inventory `v` was validated with. `next_page_id` gives a fresh page id each
/// time it is called. Core has no random source, so the caller brings one. It is called once
/// per page, and only when some page has a pin.
pub fn build_payload(
    v: &Validated,
    inv: &Inventory,
    next_page_id: &mut dyn FnMut() -> PageUuid,
) -> Result<WirePayload, PayloadError> {
    build_within(v, inv, next_page_id, &WriteLimits::default())
}

/// Depth of the icon state in the request (the request dictionary is 1).
const STATE_DEPTH: usize = 2;

/// [`build_payload`] with explicit write limits.
pub(crate) fn build_within(
    v: &Validated,
    inv: &Inventory,
    next_page_id: &mut dyn FnMut() -> PageUuid,
    limits: &WriteLimits,
) -> Result<WirePayload, PayloadError> {
    let Assembled {
        state,
        ignored,
        page_uuids,
        ..
    } = assemble(v, inv, next_page_id, limits)?;
    let framed = frame_within(&state, v.flags().plist_format, limits)?;
    crate::selfcheck::check(&framed, limits, v, inv, &page_uuids)?;
    let hash = Sha256::digest(&framed).into();
    Ok(WirePayload {
        state,
        framed,
        hash,
        ignored,
        inventory: inv.stamp(),
        page_uuids,
    })
}

/// An icon state, and what assembling it charged.
struct Assembled {
    state: Value,
    ignored: Vec<DisplayId>,
    page_uuids: Vec<PageUuid>,
    /// Read by the tests: it must equal what the finished state costs.
    #[cfg_attr(not(test), expect(dead_code))]
    budget: Budget,
}

/// Steps 1 to 5: the icon state, every part charged before it is copied.
fn assemble(
    v: &Validated,
    inv: &Inventory,
    next_page_id: &mut dyn FnMut() -> PageUuid,
    limits: &WriteLimits,
) -> Result<Assembled, PayloadError> {
    if v.target().read_only().is_some() {
        return Err(PayloadError::ReadOnly);
    }
    if inv.stamp() != v.inventory_stamp() {
        return Err(PayloadError::InventoryChanged);
    }
    let mut enc = Encoder {
        v,
        inv,
        budget: Budget::new(limits),
    };
    // The list form cannot say which apps stay off the screen, and it cannot carry the pins
    // every write needs (step 5).
    if v.flags().state_form == StateForm::List {
        return Err(PayloadError::ListFormUnsafe);
    }
    // State, then `buttonBar`/`iconLists`, then a page, then its items.
    let (list_depth, page_items) = (STATE_DEPTH + 1, STATE_DEPTH + 3);
    enc.budget.shell(STATE_DEPTH)?;
    enc.budget.text("buttonBar")?;
    enc.budget.text("iconLists")?;
    enc.budget.shell(list_depth)?;
    enc.budget.shell(list_depth)?;
    let dock: Vec<Value> = v
        .target()
        .dock()
        .iter()
        .map(|t| enc.dock_tile(t, list_depth + 1))
        .collect::<Result<_, _>>()?;
    let mut pages = Vec::with_capacity(v.target().pages().len());
    for p in v.target().pages() {
        let depth = page_items - 1;
        enc.budget.shell(depth)?;
        pages.push(Value::Array(enc.page(p, depth + 1)?));
    }
    enc.budget.text("ignored")?;
    enc.budget.shell(STATE_DEPTH + 1)?;
    let ignored = ignored_list(v, inv, &mut enc.budget)?;
    let mut state = Dictionary::new();
    state.insert("buttonBar".to_owned(), Value::Array(dock));
    state.insert("iconLists".to_owned(), Value::Array(pages));
    state.insert(
        "ignored".to_owned(),
        Value::Array(
            ignored
                .iter()
                .map(|d| Value::String(d.as_str().to_owned()))
                .collect(),
        ),
    );
    let page_uuids = pin_metadata(v, &mut state, next_page_id, &mut enc.budget)?;
    let state = Value::Dictionary(state);
    Ok(Assembled {
        state,
        ignored,
        page_uuids,
        budget: enc.budget,
    })
}

/// `ignored = home_eligible(inventory) - on_screen` (step 3), sorted, plus the web items the
/// switch lets go. Then the overlap check (step 4). `on_screen` holds every item on the screen
/// by the id SpringBoard knows it by, web clips and web apps included, so an id on the wire is
/// never in `ignored`. Each id is charged to `budget` before it is copied.
fn ignored_list(
    v: &Validated,
    inv: &Inventory,
    budget: &mut Budget,
) -> Result<Vec<DisplayId>, PayloadError> {
    let include_hidden = v.flags().ignored_hidden == IgnoredHidden::Include;
    let mut ignored = Vec::new();
    for app in inv.home_eligible(include_hidden) {
        let id = app.bundle.as_str();
        if v.on_screen.contains(id) {
            continue;
        }
        budget.text(id)?;
        ignored.extend(DisplayId::parse(id).ok());
    }
    for id in &v.removed_web {
        budget.text(id.as_str())?;
        ignored.push(id.clone());
    }
    ignored.sort();
    ignored.dedup();
    // By construction there is no overlap. The check stays so a later change cannot make one
    // go out: IS refuses it, and tidy never drops an id in silence.
    let overlap = ignored
        .iter()
        .filter(|id| v.on_screen.contains(id.as_str()))
        .count();
    if overlap > 0 {
        return Err(PayloadError::Overlap(overlap));
    }
    Ok(ignored)
}

/// Step 5: one fresh id per page and `listMetadata` that pins every item with an id of its own
/// ([`page_pins`]) on every page. A read shows neither pins nor gaps (P18), so the phone may
/// hold pins or gaps the draft does not show. A page that goes out without pins keeps them on a
/// phone that does not close gaps, and loses them on one that does: the items land on different
/// cells, in the same order, so a readback cannot tell. A page whose items are all pinned lands
/// on the draft's cells whatever the phone held. Every part is charged to `budget` before it is
/// built.
fn pin_metadata(
    v: &Validated,
    state: &mut Dictionary,
    next_page_id: &mut dyn FnMut() -> PageUuid,
    budget: &mut Budget,
) -> Result<Vec<PageUuid>, PayloadError> {
    let pages = v.target().pages();
    let pins = pages
        .iter()
        .map(|p| page_pins(v, p))
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen = HashSet::new();
    let mut uuids = Vec::with_capacity(pages.len());
    for _ in pages {
        let u = next_page_id();
        if !seen.insert(u.clone()) {
            return Err(PayloadError::DuplicatePageUuid);
        }
        uuids.push(u);
    }
    // Charge both values, as `Budget::charge` would on the finished ones, before any is built.
    let depth = STATE_DEPTH + 1;
    budget.text("listUniqueIdentifiers")?;
    budget.shell(depth)?;
    for u in &uuids {
        budget.text(u.as_str())?;
    }
    budget.text("listMetadata")?;
    budget.shell(depth)?;
    for (fixed, u) in pins.iter().zip(&uuids) {
        if fixed.is_empty() {
            continue;
        }
        budget.text(u.as_str())?;
        budget.shell(depth + 1)?;
        budget.text("fixedLocations")?;
        budget.shell(depth + 2)?;
        for (id, _) in fixed {
            budget.text(id)?;
            budget.scalar()?;
        }
        for key in ["fixedLocationsGridColumns", "fixedLocationsGridRows"] {
            budget.text(key)?;
            budget.scalar()?;
        }
    }
    let mut meta = Dictionary::new();
    for (fixed, u) in pins.iter().zip(&uuids) {
        if fixed.is_empty() {
            continue;
        }
        let fixed: Dictionary = fixed
            .iter()
            .map(|(id, cell)| {
                (
                    (*id).to_owned(),
                    Value::Integer(Integer::from(u64::from(cell.get()))),
                )
            })
            .collect();
        let mut entry = Dictionary::new();
        entry.insert("fixedLocations".to_owned(), Value::Dictionary(fixed));
        entry.insert(
            "fixedLocationsGridColumns".to_owned(),
            Value::Integer(Integer::from(4u64)),
        );
        entry.insert(
            "fixedLocationsGridRows".to_owned(),
            Value::Integer(Integer::from(6u64)),
        );
        meta.insert(u.as_str().to_owned(), Value::Dictionary(entry));
    }
    let list = Value::Array(
        uuids
            .iter()
            .map(|u| Value::String(u.as_str().to_owned()))
            .collect(),
    );
    state.insert("listUniqueIdentifiers".to_owned(), list);
    state.insert("listMetadata".to_owned(), Value::Dictionary(meta));
    Ok(uuids)
}

/// Every item of page `p` with an id of its own, at the cell it goes out on: the draft's cell on
/// an unlocked page ([`place_page`] with its pins), the first-fit cell of the source's list on a
/// locked page. The id is the one SpringBoard keys a pin by: `displayIdentifier`, else
/// `bundleIdentifier`. A folder has none (P35). The ids are borrowed: they are charged before
/// anything copies them.
fn page_pins<'v>(v: &'v Validated, p: &'v Page) -> Result<Vec<(&'v str, Cell)>, PayloadError> {
    let bad = || PayloadError::Placement(p.key());
    if p.lock().is_some() {
        let items = v
            .fixed
            .locked
            .get(&p.key())
            .ok_or(PayloadError::LockedPageMissing)?;
        let cells = list_cells(v.grid(), items).ok_or_else(bad)?;
        return Ok(items
            .iter()
            .zip(cells)
            .filter_map(|(item, c)| Some((item_id(item).filter(|id| !id.is_empty())?, c)))
            .collect());
    }
    let cells = place_page(v.grid(), p.tiles(), p.pins()).map_err(|_| bad())?;
    Ok(p.tiles()
        .iter()
        .zip(cells)
        .filter_map(|(t, c)| {
            let raw = match t {
                Tile::Folder(_) => return None,
                Tile::Icon(i) => &i.raw,
                Tile::Widget(w) => w.raw(),
                Tile::Opaque(o) => o.raw(),
            };
            let id = raw
                .get_str("displayIdentifier")
                .or_else(|| raw.get_str("bundleIdentifier"))?;
            (!id.is_empty()).then_some((id, c))
        })
        .collect())
}

/// Step 1 encodes each item into the payload. `budget` is charged with every item, at the depth
/// it goes out at, before it is copied, so the write limits hold while the state is assembled,
/// not only after. Keys and values the encoder adds are charged too.
struct Encoder<'a> {
    v: &'a Validated,
    inv: &'a Inventory,
    budget: Budget,
}

/// The dictionary an icon goes out as: its raw dictionary, with `iconModDate` cut to a whole
/// second when `precision` says so and tidy models the icon. Nothing else of an item changes, and
/// an unknown icon never changes.
pub(crate) fn wire_icon(i: &Icon, precision: DatePrecision) -> Dictionary {
    let mut d = i.raw.as_dictionary().clone();
    let owned = matches!(
        i.kind,
        IconKind::App { .. } | IconKind::Offloaded | IconKind::WebClip | IconKind::WebApp { .. }
    );
    if owned
        && precision == DatePrecision::Seconds
        && let Some(Value::Date(date)) = d.get_mut("iconModDate")
    {
        *date = whole_second_date(*date);
    }
    d
}

impl Encoder<'_> {
    fn dock_tile(&mut self, t: &DockTile, depth: usize) -> Result<Value, PayloadError> {
        match t {
            DockTile::Icon(i) => self.icon(i, depth),
            DockTile::Folder(f) => self.folder(f, depth),
        }
    }

    fn tile(&mut self, t: &Tile, depth: usize) -> Result<Value, PayloadError> {
        match t {
            Tile::Icon(i) => self.icon(i, depth),
            Tile::Folder(f) => self.folder(f, depth),
            Tile::Widget(w) => {
                self.budget.charge_dict(w.raw().as_dictionary(), depth)?;
                if let Some(s) = added_unique(w) {
                    self.budget.text("uniqueIdentifier")?;
                    self.budget.text(s)?;
                }
                Ok(Value::Dictionary(wire_widget(w)))
            }
            Tile::Opaque(o) => {
                self.budget.charge_dict(o.raw().as_dictionary(), depth)?;
                Ok(Value::Dictionary(o.raw().as_dictionary().clone()))
            }
        }
    }

    /// The items of one page, in the order they go out, each at `depth`. A locked page is the
    /// source's items. A page with pins is sorted by cell (P19). Any other page keeps its order.
    fn page(&mut self, p: &Page, depth: usize) -> Result<Vec<Value>, PayloadError> {
        if p.lock().is_some() {
            let items = self
                .v
                .fixed
                .locked
                .get(&p.key())
                .ok_or(PayloadError::LockedPageMissing)?;
            for item in items {
                self.budget.charge(item, depth)?;
            }
            return Ok(items.clone());
        }
        let order = page_order(self.v.grid(), p.tiles(), p.pins())
            .map_err(|_| PayloadError::Placement(p.key()))?;
        order
            .into_iter()
            .map(|i| self.tile(&p.tiles()[i], depth))
            .collect()
    }

    /// An icon as the phone sent it (see [`wire_icon`]). An app from the App Library is already
    /// in the form the inventory gives (P9): validation checks that.
    fn icon(&mut self, i: &Icon, depth: usize) -> Result<Value, PayloadError> {
        if self.v.new_apps.contains(&i.id)
            && matches!(i.kind, IconKind::App { .. } | IconKind::Offloaded)
        {
            let form = match &i.id {
                ItemId::Display(d) => self.inv.library_raw(d.as_str()),
                _ => None,
            };
            if form.as_ref() != Some(&i.raw) {
                return Err(PayloadError::NotInstalled);
            }
        }
        self.budget.charge_dict(i.raw.as_dictionary(), depth)?;
        Ok(Value::Dictionary(wire_icon(
            i,
            self.v.flags().date_precision,
        )))
    }

    /// A folder as [`wire_folder`] rebuilds it, its icons through [`Encoder::icon`]. The folder
    /// is at `depth`, `iconLists` one below, a folder page two below, its icons three below. The
    /// keys `wire_folder` adds are charged before it builds the folder.
    fn folder(&mut self, f: &Folder, depth: usize) -> Result<Value, PayloadError> {
        let rest = f.rest().as_dictionary();
        let custom = match f.name() {
            FolderName::Custom(s) => Some(&**s),
            FolderName::Default { .. } => None,
        };
        // A name of the model replaces a `displayName` the read had (a Boolean, say): the name
        // is charged, not the value it replaces.
        let renamed = custom.is_some().then_some("displayName");
        self.budget.charge_dict_without(rest, depth, renamed)?;
        for (key, value) in [
            ("iconLists", None),
            ("listType", Some("folder")),
            ("displayName", custom),
        ] {
            let had = rest.contains_key(key);
            if had && Some(key) != renamed || key == "displayName" && custom.is_none() {
                continue;
            }
            if !had {
                self.budget.text(key)?;
            }
            // `iconLists` is charged below, item by item.
            if let Some(v) = value {
                self.budget.text(v)?;
            }
        }
        self.budget.shell(depth + 1)?;
        let mut lists = Vec::with_capacity(f.pages().len());
        for p in f.pages() {
            self.budget.shell(depth + 2)?;
            let icons = p
                .icons()
                .map(|i| self.icon(i, depth + 3))
                .collect::<Result<_, _>>()?;
            lists.push(Value::Array(icons));
        }
        Ok(Value::Dictionary(wire_folder(f, Value::Array(lists))))
    }
}

/// Rebuild a folder dictionary in the order of the read (P5). `listType` is `folder`,
/// `iconLists` is `lists` and a custom `displayName` comes from the model. Keys the read did not
/// have go at the end. Every other key is the phone's own. Decode cuts only an `iconType` of
/// `"folder"` from `rest`, so that one goes; any other value goes out as read, and the
/// self-check refuses it (K5).
pub(crate) fn wire_folder(f: &Folder, lists: Value) -> Dictionary {
    let custom = match f.name() {
        FolderName::Custom(s) => Some(Value::String(s.to_string())),
        FolderName::Default { .. } => None,
    };
    let mut out = Dictionary::new();
    for key in f.key_order() {
        match key.as_str() {
            "iconLists" => {
                out.insert(key.clone(), lists.clone());
            }
            "listType" => {
                out.insert(key.clone(), Value::String("folder".to_owned()));
            }
            other => {
                let v = match (other, &custom) {
                    ("displayName", Some(name)) => Some(name.clone()),
                    _ => f.rest().get(other).cloned(),
                };
                if let Some(v) = v {
                    out.insert(key.clone(), v);
                }
            }
        }
    }
    if !out.contains_key("iconLists") {
        out.insert("iconLists".to_owned(), lists);
    }
    if !out.contains_key("listType") {
        out.insert("listType".to_owned(), Value::String("folder".to_owned()));
    }
    if let Some(name) = custom
        && !out.contains_key("displayName")
    {
        out.insert("displayName".to_owned(), name);
    }
    for (k, v) in f.rest().as_dictionary() {
        if !out.contains_key(k) {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

/// A widget as read. A configured single widget with no `uniqueIdentifier` gets one equal to its
/// `userSelectedElementIdentifier`, or SpringBoard invents a new id (P12).
pub(crate) fn wire_widget(w: &Widget) -> Dictionary {
    let mut d = w.raw().as_dictionary().clone();
    if let Some(s) = added_unique(w) {
        d.insert("uniqueIdentifier".to_owned(), Value::String(s.to_owned()));
    }
    d
}

/// The `uniqueIdentifier` [`wire_widget`] adds to `w`, if any. The encoder charges it before
/// the copy.
fn added_unique(w: &Widget) -> Option<&str> {
    match w.body() {
        WidgetBody::Single {
            unique: None,
            selected: Some(s),
        } if !w.raw().as_dictionary().contains_key("uniqueIdentifier") => Some(s),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_uuids_are_checked_and_uppercased() {
        let u = PageUuid::parse("0a1b2c3d-0000-4000-8000-00000000abcd").unwrap();
        assert_eq!(u.as_str(), "0A1B2C3D-0000-4000-8000-00000000ABCD");
        for bad in [
            "",
            "x",
            "0a1b2c3d-0000-4000-8000-00000000abc",
            "0a1b2c3d00004000800000000000abcd",
            "0a1b2c3g-0000-4000-8000-00000000abcd",
        ] {
            assert_eq!(PageUuid::parse(bad), Err(BadPageUuid), "{bad}");
        }
    }

    #[test]
    fn a_view_only_layout_is_refused_even_if_it_reached_the_builder() {
        use std::sync::Arc;

        use bytes::Bytes;

        use crate::device::{RawInventory, Udid};
        use crate::inventory::{HelperList, decode_inventory};
        use crate::layout::Grid;
        use crate::raw::RawReply;
        use crate::session::Session;
        use crate::validate::{Source, WriteContext, validate};
        use crate::wire::WireFlags;

        let doc = |body: &str| RawReply::parse(crate::raw::xml_body_to_binary(body)).unwrap();
        let good = doc(
            "<array><array/><array><dict><key>bundleIdentifier</key><string>x.a</string>\
            <key>displayIdentifier</key><string>x.a</string></dict></array></array>",
        );
        let unknown = doc(
            "<dict><key>buttonBar</key><array/><key>iconLists</key><array/>\
            <key>today</key><dict/></dict>",
        );
        let grid = Arc::new(Grid::default());
        let good_session = Session::read(&good, grid.clone()).unwrap().0;
        let good_layout = good_session.base().clone();
        let view_only = Session::read(&unknown, grid).unwrap().0.base().clone();
        assert!(view_only.read_only().is_some());

        let lookup = crate::raw::RawMessage::parse(Bytes::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">\
            <dict><key>Status</key><string>Complete</string>\
            <key>LookupResult</key><dict><key>x.a</key><dict>\
            <key>CFBundleIdentifier</key><string>x.a</string>\
            <key>ApplicationType</key><string>User</string></dict></dict></dict></plist>",
        ))
        .unwrap();
        let inv = decode_inventory(
            &RawInventory::new(lookup.clone(), &lookup).unwrap(),
            &HelperList::default(),
        )
        .unwrap();
        let udid = Udid::parse("00000000-0000000000000000").unwrap();
        let v = validate(
            &good_layout,
            &WriteContext {
                source: Source::of(&udid, &good_session),
                inventory: &inv,
                grid: &Grid::default(),
                flags: &WireFlags::default(),
            },
        )
        .unwrap();
        let mut ids = || PageUuid::parse("0000AAAA-0000-4000-8000-000000000001").unwrap();
        assert!(build_payload(&v, &inv, &mut ids).is_ok());
        let v = v.with_target(view_only);
        assert_eq!(
            build_payload(&v, &inv, &mut ids).unwrap_err(),
            PayloadError::ReadOnly
        );
    }

    mod self_check {
        use std::fmt::Write as _;
        use std::sync::Arc;

        use bytes::Bytes;

        use super::super::*;
        use crate::device::{RawInventory, Udid};
        use crate::edit::{Container, Place};
        use crate::inventory::{HelperList, decode_inventory};
        use crate::layout::{Grid, Layout};
        use crate::raw::RawReply;
        use crate::session::Session;
        use crate::validate::{Source, WriteContext, validate};
        use crate::wire::WireFlags;

        fn doc(body: &str) -> RawReply {
            RawReply::parse(crate::raw::xml_body_to_binary(body)).unwrap()
        }

        fn app(id: &str) -> String {
            format!(
                "<dict><key>bundleIdentifier</key><string>{id}</string>\
                 <key>displayIdentifier</key><string>{id}</string></dict>"
            )
        }

        fn inventory(ids: &[&str]) -> Inventory {
            let mut entries = String::new();
            for id in ids {
                let _ = write!(
                    entries,
                    "<key>{id}</key><dict><key>CFBundleIdentifier</key><string>{id}</string>\
                     <key>ApplicationType</key><string>User</string></dict>"
                );
            }
            let raw = crate::raw::RawMessage::parse(Bytes::from(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">\
                 <dict><key>Status</key><string>Complete</string>\
                 <key>LookupResult</key><dict>{entries}</dict></dict></plist>"
            )))
            .unwrap();
            decode_inventory(
                &RawInventory::new(raw.clone(), &raw).unwrap(),
                &HelperList::default(),
            )
            .unwrap()
        }

        /// Validate the unchanged source, then put `edit(base)` in its place, as a bug between
        /// `validate` and `build_payload` would.
        fn swapped(
            reply: &str,
            ids: &[&str],
            edit: impl FnOnce(&Layout, &Inventory) -> Layout,
        ) -> Result<WirePayload, PayloadError> {
            let reply = doc(reply);
            let session = Session::read(&reply, Arc::new(Grid::default())).unwrap().0;
            let inv = inventory(ids);
            let udid = Udid::parse("00000000-0000000000000000").unwrap();
            let v = validate(
                session.base(),
                &WriteContext {
                    source: Source::of(&udid, &session),
                    inventory: &inv,
                    grid: &Grid::default(),
                    flags: &WireFlags::default(),
                },
            )
            .unwrap();
            let target = edit(session.base(), &inv);
            let v = v.with_target(target);
            let mut n = 0u64;
            build_payload(&v, &inv, &mut || {
                n += 1;
                PageUuid::parse(&format!("0000AAAA-0000-4000-8000-{n:012X}")).unwrap()
            })
        }

        fn first_page(l: &Layout) -> Place {
            Place {
                container: Container::Page(l.pages()[0].key()),
                index: 0,
            }
        }

        #[test]
        fn the_unchanged_target_passes() {
            let r = swapped(
                &format!("<array><array/><array>{}</array></array>", app("x.a")),
                &["x.a", "x.b"],
                |base, _| base.clone(),
            );
            assert!(r.is_ok(), "{r:?}");
        }

        #[test]
        fn an_app_both_on_the_screen_and_in_ignored_is_refused() {
            let r = swapped(
                &format!("<array><array/><array>{}</array></array>", app("x.a")),
                &["x.a", "x.b"],
                |base, inv| {
                    base.from_library(inv.library_icon("x.b").unwrap(), first_page(base))
                        .unwrap()
                },
            );
            assert_eq!(
                r.unwrap_err(),
                PayloadError::SelfCheck(SelfCheckError::Ignored)
            );
        }

        #[test]
        fn an_app_on_no_page_and_not_in_ignored_is_refused() {
            let r = swapped(
                &format!(
                    "<array><array/><array>{}</array><array>{}</array></array>",
                    app("x.a"),
                    app("x.b")
                ),
                &["x.a", "x.b"],
                |base, _| {
                    Layout::new(
                        base.grid().clone(),
                        Arc::new(base.dock().to_vec()),
                        base.pages()[..1].to_vec(),
                    )
                    .unwrap()
                },
            );
            assert_eq!(
                r.unwrap_err(),
                PayloadError::SelfCheck(SelfCheckError::Uncovered)
            );
        }

        /// A second copy of an app, under another item id: the model sees two items, the wire
        /// one id twice (K3). Round 3: a locked page with a bare string is refused by K1, so the
        /// copy comes from a page tidy models.
        #[test]
        fn a_second_copy_of_an_app_is_refused() {
            let r = swapped(
                &format!(
                    "<array><array/><array>{}</array><array>{}</array></array>",
                    app("x.a"),
                    app("x.b")
                ),
                &["x.a", "x.b"],
                |base, _| {
                    let crate::item::Tile::Icon(b) = &base.pages()[1].tiles()[0] else {
                        panic!("an icon")
                    };
                    let mut copy = b.clone();
                    copy.id = ItemId::Display(DisplayId::parse("x.copy").unwrap());
                    let p = &base.pages()[0];
                    let mut tiles = p.tiles().to_vec();
                    tiles.push(crate::item::Tile::Icon(copy));
                    let page = crate::layout::Page::new(p.key(), tiles, p.pins().clone());
                    let mut pages = base.pages().to_vec();
                    pages[0] = Arc::new(page);
                    Layout::new(base.grid().clone(), Arc::new(base.dock().to_vec()), pages).unwrap()
                },
            );
            assert_eq!(
                r.unwrap_err(),
                PayloadError::SelfCheck(SelfCheckError::NotKept(KeepRule::DuplicateId))
            );
        }

        /// Finding 7 of round 2: the write budget is charged per item while the state is
        /// assembled, before the item is copied. A 17 MiB dock app stops the assembly at the
        /// dock; the page after it, which would fail on its own (a locked page with no source
        /// items), is never reached. Before the fix the dock was copied whole and the page
        /// error came first.
        #[test]
        fn the_write_budget_stops_assembly_at_the_item() {
            // 17 MiB + 1 byte of zeros, as base64.
            let blob = "A".repeat(23_767_724);
            let big = format!(
                "<dict><key>bundleIdentifier</key><string>x.big</string>\
                 <key>displayIdentifier</key><string>x.big</string>\
                 <key>x-blob</key><data>{blob}</data></dict>"
            );
            let r = swapped(
                &format!(
                    "<array><array>{big}</array><array>{}</array></array>",
                    app("x.a")
                ),
                &["x.big", "x.a"],
                |base, _| {
                    let other = doc("<array><array/><array><string>x.a</string></array></array>");
                    let locked = Session::read(&other, Arc::new(Grid::default()))
                        .unwrap()
                        .0
                        .base()
                        .pages()[0]
                        .clone();
                    assert!(locked.lock().is_some());
                    Layout::new(
                        base.grid().clone(),
                        Arc::new(base.dock().to_vec()),
                        vec![locked],
                    )
                    .unwrap()
                },
            );
            assert_eq!(
                r.unwrap_err(),
                PayloadError::Frame(FrameError::OverLimit {
                    max: 16 * 1024 * 1024
                })
            );
        }

        /// Round 3, finding 7: depth is charged while the state is assembled. A dock app
        /// whose `x-nest` sits within the read limits but past the write depth stops the
        /// assembly at the dock; the page after it, which would fail on its own, is never
        /// reached. On e089d00 the dock was copied and the page error came first.
        #[test]
        fn the_write_budget_charges_depth_during_assembly() {
            let nest = format!("{}{}", "<array>".repeat(29), "</array>".repeat(29));
            let deep = format!(
                "<dict><key>bundleIdentifier</key><string>x.deep</string>\
                 <key>displayIdentifier</key><string>x.deep</string>\
                 <key>x-nest</key>{nest}</dict>"
            );
            let r = swapped(
                &format!(
                    "<array><array>{deep}</array><array>{}</array></array>",
                    app("x.a")
                ),
                &["x.deep", "x.a"],
                |base, _| {
                    let other = doc(&format!(
                        "<array><array/><array>{}<string>x.a</string></array></array>",
                        app("x.b")
                    ));
                    let locked = Session::read(&other, Arc::new(Grid::default()))
                        .unwrap()
                        .0
                        .base()
                        .pages()[0]
                        .clone();
                    assert!(locked.lock().is_some());
                    Layout::new(
                        base.grid().clone(),
                        Arc::new(base.dock().to_vec()),
                        vec![locked],
                    )
                    .unwrap()
                },
            );
            assert_eq!(
                r.unwrap_err(),
                PayloadError::Frame(FrameError::TooDeep { max: 32 })
            );
        }

        /// Round 3, finding 7: assembly charges every part of the state, the keys the encoder
        /// adds (a folder's `listType` and name, a widget's `uniqueIdentifier`, the state's own
        /// keys), the `ignored` list and the pin metadata included: the budget at the end is
        /// what the finished state costs. Round 5: every write pins, and a renamed folder's
        /// name replaces the value it had.
        #[test]
        fn the_write_budget_charges_every_part_of_the_state() {
            let reply = doc(&format!(
                "<array><array>{a}<dict><key>displayName</key><string>Dock</string>\
                 <key>iconLists</key><array><array>{b}{c}</array></array>\
                 <key>listType</key><string>folder</string></dict></array>\
                 <array><dict><key>displayIdentifier</key><string>x.widget</string>\
                 <key>elementType</key><string>widget</string>\
                 <key>gridSize</key><string>small</string>\
                 <key>userSelectedElementIdentifier</key><string>cfg</string></dict></array>\
                 <array>{d}{e}<dict><key>displayName</key><true/>\
                 <key>iconLists</key><array><array>{f}</array></array>\
                 <key>listType</key><string>folder</string></dict></array></array>",
                a = app("x.a"),
                b = app("x.b"),
                c = app("x.c"),
                d = app("x.d"),
                e = app("x.e"),
                f = app("x.f"),
            ));
            let session = Session::read(&reply, Arc::new(Grid::default())).unwrap().0;
            let ids = ["x.a", "x.b", "x.c", "x.d", "x.e", "x.f", "x.off1", "x.off2"];
            let inv = inventory(&ids);
            let udid = Udid::parse("00000000-0000000000000000").unwrap();
            let base = session.base();
            let pinned = base
                .pin(
                    &ItemId::Display(DisplayId::parse("x.e").unwrap()),
                    crate::id::Cell::new(7).unwrap(),
                )
                .unwrap();
            // Round 5: a folder whose read had a Boolean `displayName`, renamed. The name goes
            // out in place of the Boolean.
            let crate::item::Tile::Folder(f) = &base.pages()[1].tiles()[2] else {
                panic!("a folder")
            };
            let renamed = base.rename_folder(f.key(), "Renamed").unwrap();
            for target in [base.clone(), pinned, renamed] {
                let flags = WireFlags::default();
                let inv_for = inv.clone();
                let v = validate(
                    &target,
                    &WriteContext {
                        source: Source::of(&udid, &session),
                        inventory: &inv_for,
                        grid: &Grid::default(),
                        flags: &flags,
                    },
                )
                .unwrap();
                let mut n = 0u64;
                let limits = WriteLimits::default();
                let got = assemble(
                    &v,
                    &inv_for,
                    &mut || {
                        n += 1;
                        PageUuid::parse(&format!("0000AAAA-0000-4000-8000-{n:012X}")).unwrap()
                    },
                    &limits,
                )
                .unwrap();
                let mut whole = crate::wire::Budget::new(&limits);
                whole.charge(&got.state, STATE_DEPTH).unwrap();
                assert_eq!(got.budget.totals(), whole.totals());
            }
        }

        #[test]
        fn a_dropped_opaque_item_is_refused() {
            let opaque = "<dict><key>displayIdentifier</key><string>x.predictions</string>\
                          <key>elementType</key><string>appPredictions</string>\
                          <key>gridSize</key><string>small</string></dict>";
            // A widget-like item has a page of its own (K8).
            let r = swapped(
                &format!(
                    "<array><array/><array>{opaque}</array><array>{}{}</array></array>",
                    app("x.a"),
                    app("x.b")
                ),
                &["x.a", "x.b"],
                |base, _| {
                    Layout::new(
                        base.grid().clone(),
                        Arc::new(base.dock().to_vec()),
                        vec![base.pages()[1].clone()],
                    )
                    .unwrap()
                },
            );
            assert_eq!(
                r.unwrap_err(),
                PayloadError::SelfCheck(SelfCheckError::Opaque)
            );
        }
    }

    #[test]
    fn errors_print_fixed_text() {
        assert_eq!(
            PayloadError::Overlap(2).to_string(),
            "2 app(s) are both on the screen and in `ignored`"
        );
    }
}
