//! `build_payload` (O§5): a [`Validated`] layout to the bytes of one `setIconState`.
//!
//! Steps:
//!
//! 1. Encode the dock and the pages. An item goes out as the phone sent it (P6, P13), except for
//!    the changes of spec §7.2: folders are rebuilt (P5), a configured single widget gets its
//!    `uniqueIdentifier` (P12), and an app from the App Library is made fresh (P9).
//! 2. A page with pins goes out in screen order (P19).
//! 3. `ignored` is every eligible app that is not on the screen (P2, P3).
//! 4. Check that `ignored` and the apps on the screen do not overlap.
//! 5. Pins: page ids and `listMetadata` (spec §5.1).
//! 6. Whole-second dates, XML, frame, hash.
//!
//! A locked page goes out as the source sent it, item by item (G3).

use std::collections::HashSet;

use bytes::Bytes;
use plist::{Dictionary, Integer, Value};
use sha2::{Digest, Sha256};

use crate::id::{DisplayId, ItemId, PageKey};
use crate::inventory::{Inventory, InventoryStamp};
use crate::item::{DockTile, Folder, FolderName, Icon, IconKind, Tile, Widget, WidgetBody};
use crate::layout::Page;
use crate::raw::RawDict;
use crate::validate::{Validated, page_order};
use crate::wire::{
    DatePrecision, FrameError, IgnoredHidden, StateForm, frame_set_icon_state, normalize_dates,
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
    /// A pin names an item with no display id.
    #[error("a pin names an item with no id of its own")]
    PinWithoutId,
    /// The page id source gave the same id twice.
    #[error("two pages got the same page id")]
    DuplicatePageUuid,
    /// The list form needs an empty `ignored` and no pin. [`validate`](crate::validate()) refuses
    /// it otherwise, so this is a second guard.
    #[error("the list form cannot carry `ignored` or pins")]
    ListFormUnsafe,
    /// A locked page has no raw items. [`Validated`] always has them.
    #[error("a locked page has no source items")]
    LockedPageMissing,
    #[error(transparent)]
    Frame(#[from] FrameError),
}

/// The bytes of one `setIconState`, and what the readback needs to know about them.
#[derive(Clone, Debug)]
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
    if v.target().read_only().is_some() {
        return Err(PayloadError::ReadOnly);
    }
    if inv.stamp() != v.inventory_stamp() {
        return Err(PayloadError::InventoryChanged);
    }
    let enc = Encoder { v, inv };
    let dock: Vec<Value> = v
        .target()
        .dock()
        .iter()
        .map(|t| enc.dock_tile(t))
        .collect::<Result<_, _>>()?;
    let mut pages = Vec::with_capacity(v.target().pages().len());
    for p in v.target().pages() {
        pages.push(Value::Array(enc.page(p)?));
    }
    let ignored = ignored_list(v, inv)?;
    let (state, ignored, page_uuids) = match v.flags().state_form {
        StateForm::Dict => {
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
            let uuids = pin_metadata(v, &mut state, next_page_id)?;
            (Value::Dictionary(state), ignored, uuids)
        }
        StateForm::List => {
            // The list form cannot say which apps stay off the screen, and it cannot carry pins.
            let pinned = v.target().pages().iter().any(|p| !p.pins().is_empty());
            if !ignored.is_empty() || pinned {
                return Err(PayloadError::ListFormUnsafe);
            }
            let mut lists = Vec::with_capacity(pages.len() + 1);
            lists.push(Value::Array(dock));
            lists.extend(pages);
            (Value::Array(lists), Vec::new(), Vec::new())
        }
    };

    let mut state = state;
    if v.flags().date_precision == DatePrecision::Seconds {
        normalize_dates(&mut state);
    }
    let framed = frame_set_icon_state(&state, v.flags().plist_format)?;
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

/// `ignored = home_eligible(inventory) - on_screen` (step 3), sorted, plus the web items the
/// switch lets go. Then the overlap check (step 4).
fn ignored_list(v: &Validated, inv: &Inventory) -> Result<Vec<DisplayId>, PayloadError> {
    let include_hidden = v.flags().ignored_hidden == IgnoredHidden::Include;
    let mut ignored: Vec<DisplayId> = inv
        .home_eligible(include_hidden)
        .filter_map(|a| DisplayId::parse(a.bundle.as_str()).ok())
        .filter(|id| !v.on_screen.contains(id))
        .collect();
    ignored.extend(v.removed_web.iter().cloned());
    ignored.sort();
    ignored.dedup();
    // By construction there is no overlap. The check stays so a later change cannot make one
    // go out: IS refuses it, and tidy never drops an id in silence.
    let overlap = ignored
        .iter()
        .filter(|id| v.on_screen.contains(*id))
        .count();
    if overlap > 0 {
        return Err(PayloadError::Overlap(overlap));
    }
    Ok(ignored)
}

/// Step 5: with a pin on any page, one fresh id per page and `listMetadata` for pinned pages.
fn pin_metadata(
    v: &Validated,
    state: &mut Dictionary,
    next_page_id: &mut dyn FnMut() -> PageUuid,
) -> Result<Vec<PageUuid>, PayloadError> {
    let pages = v.target().pages();
    if pages.iter().all(|p| p.pins().is_empty()) {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::new();
    let mut uuids = Vec::with_capacity(pages.len());
    for _ in pages {
        let u = next_page_id();
        if !seen.insert(u.clone()) {
            return Err(PayloadError::DuplicatePageUuid);
        }
        uuids.push(u);
    }
    let mut meta = Dictionary::new();
    for (p, u) in pages.iter().zip(&uuids) {
        if p.pins().is_empty() {
            continue;
        }
        let mut fixed = Dictionary::new();
        for (id, cell) in p.pins().iter() {
            let ItemId::Display(d) = id else {
                return Err(PayloadError::PinWithoutId);
            };
            fixed.insert(
                d.as_str().to_owned(),
                Value::Integer(Integer::from(u64::from(cell.get()))),
            );
        }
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
    state.insert(
        "listUniqueIdentifiers".to_owned(),
        Value::Array(
            uuids
                .iter()
                .map(|u| Value::String(u.as_str().to_owned()))
                .collect(),
        ),
    );
    state.insert("listMetadata".to_owned(), Value::Dictionary(meta));
    Ok(uuids)
}

struct Encoder<'a> {
    v: &'a Validated,
    inv: &'a Inventory,
}

fn dict_value(raw: &RawDict) -> Value {
    Value::Dictionary(raw.as_dictionary().clone())
}

impl Encoder<'_> {
    fn dock_tile(&self, t: &DockTile) -> Result<Value, PayloadError> {
        match t {
            DockTile::Icon(i) => self.icon(i),
            DockTile::Folder(f) => self.folder(f),
        }
    }

    fn tile(&self, t: &Tile) -> Result<Value, PayloadError> {
        match t {
            Tile::Icon(i) => self.icon(i),
            Tile::Folder(f) => self.folder(f),
            Tile::Widget(w) => Ok(widget(w)),
            Tile::Opaque(o) => Ok(dict_value(o.raw())),
        }
    }

    /// The items of one page, in the order they go out. A locked page is the source's items. A
    /// page with pins is sorted by cell (P19). Any other page keeps its order.
    fn page(&self, p: &Page) -> Result<Vec<Value>, PayloadError> {
        if p.lock().is_some() {
            return self
                .v
                .locked
                .get(&p.key())
                .cloned()
                .ok_or(PayloadError::LockedPageMissing);
        }
        let order = page_order(self.v.grid(), p.tiles(), p.pins())
            .map_err(|_| PayloadError::Placement(p.key()))?;
        order
            .into_iter()
            .map(|i| self.tile(&p.tiles()[i]))
            .collect()
    }

    /// An icon as the phone sent it, unless it comes from the App Library: then it is made from
    /// the inventory (P9).
    fn icon(&self, i: &Icon) -> Result<Value, PayloadError> {
        if self.v.new_apps.contains(&i.id)
            && matches!(i.kind, IconKind::App { .. } | IconKind::Offloaded)
        {
            let id = match &i.id {
                ItemId::Display(d) => d.as_str(),
                _ => return Ok(dict_value(&i.raw)),
            };
            let raw = self.inv.library_raw(id).ok_or(PayloadError::NotInstalled)?;
            return Ok(dict_value(&raw));
        }
        Ok(dict_value(&i.raw))
    }

    /// Rebuild a folder dictionary in the order of the read (P5). `iconType` goes, `listType` is
    /// `folder`, `iconLists` and a custom `displayName` come from the model. Keys the read did not
    /// have go at the end. Every other key is the phone's own.
    fn folder(&self, f: &Folder) -> Result<Value, PayloadError> {
        let lists = Value::Array(
            f.pages()
                .iter()
                .map(|p| {
                    p.icons()
                        .map(|i| self.icon(i))
                        .collect::<Result<Vec<_>, _>>()
                        .map(Value::Array)
                })
                .collect::<Result<_, _>>()?,
        );
        let custom = match f.name() {
            FolderName::Custom(s) => Some(Value::String(s.to_string())),
            FolderName::Default { .. } => None,
        };
        let mut out = Dictionary::new();
        for key in f.key_order() {
            match key.as_str() {
                "iconType" => {}
                "iconLists" => {
                    out.insert(key.clone(), lists.clone());
                }
                "listType" => {
                    out.insert(key.clone(), Value::String("folder".to_owned()));
                }
                "displayName" => match &custom {
                    Some(name) => {
                        out.insert(key.clone(), name.clone());
                    }
                    None => {
                        if let Some(v) = f.rest().get(key) {
                            out.insert(key.clone(), v.clone());
                        }
                    }
                },
                other => {
                    if let Some(v) = f.rest().get(other) {
                        out.insert(key.clone(), v.clone());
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
        Ok(Value::Dictionary(out))
    }
}

/// A widget as read. A configured single widget with no `uniqueIdentifier` gets one equal to its
/// `userSelectedElementIdentifier`, or SpringBoard invents a new id (P12).
fn widget(w: &Widget) -> Value {
    let mut d = w.raw().as_dictionary().clone();
    if let WidgetBody::Single {
        unique: None,
        selected: Some(s),
    } = w.body()
        && !d.contains_key("uniqueIdentifier")
    {
        d.insert("uniqueIdentifier".to_owned(), Value::String(s.to_string()));
    }
    Value::Dictionary(d)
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

        let doc = |body: &str| {
            RawReply::parse(Bytes::from(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">{body}</plist>"
            )))
            .unwrap()
        };
        let good = doc(
            "<array><array/><array><dict><key>bundleIdentifier</key><string>x.a</string>\
            <key>displayIdentifier</key><string>x.a</string></dict></array></array>",
        );
        let unknown = doc(
            "<dict><key>buttonBar</key><array/><key>iconLists</key><array/>\
            <key>today</key><dict/></dict>",
        );
        let grid = Arc::new(Grid::default());
        let good_layout = Session::read(&good, grid.clone()).unwrap().0.base().clone();
        let view_only = Session::read(&unknown, grid).unwrap().0.base().clone();
        assert!(view_only.read_only().is_some());

        let inv = decode_inventory(
            &RawInventory::new(doc(
                "<dict><key>LookupResult</key><dict><key>x.a</key><dict>\
                <key>CFBundleIdentifier</key><string>x.a</string>\
                <key>ApplicationType</key><string>User</string></dict></dict></dict>",
            )),
            &HelperList::default(),
        )
        .unwrap();
        let udid = Udid::parse("00000000-0000000000000000").unwrap();
        let v = validate(
            &good_layout,
            &WriteContext {
                source: Source {
                    udid: &udid,
                    reply: &good,
                    layout: &good_layout,
                },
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

    #[test]
    fn errors_print_fixed_text() {
        assert_eq!(
            PayloadError::Overlap(2).to_string(),
            "2 app(s) are both on the screen and in `ignored`"
        );
    }
}
