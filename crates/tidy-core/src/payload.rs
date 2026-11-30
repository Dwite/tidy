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

use crate::id::{DisplayId, ItemId, PageKey};
use crate::inventory::{Inventory, InventoryStamp};
use crate::item::{DockTile, Folder, FolderName, Icon, IconKind, Tile, Widget, WidgetBody};
use crate::layout::Page;
use crate::raw::RawDict;
use crate::validate::{Validated, page_order};
use crate::wire::{
    DatePrecision, FrameError, IgnoredHidden, StateForm, WriteLimits, frame_within,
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
    /// An id is an item more often than the source read had it.
    #[error("an id is on the screen more often than read")]
    Duplicate,
    /// An installed app is neither on the screen nor in `ignored`.
    #[error("an installed app is neither on the screen nor in `ignored`")]
    Uncovered,
    /// `ignored` names an app on the screen, a duplicate, or an id it should not.
    #[error("`ignored` is wrong")]
    Ignored,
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

/// Sizes and a hash prefix only: the state holds app names and ids (G17).
impl fmt::Debug for WirePayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "WirePayload {{ bytes: {}, hash: {:02x}{:02x}{:02x}{:02x}…, ignored: {}, \
             pages with ids: {}, inventory: {:?} }}",
            self.framed.len(),
            self.hash[0],
            self.hash[1],
            self.hash[2],
            self.hash[3],
            self.ignored.len(),
            self.page_uuids.len(),
            self.inventory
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

    let limits = WriteLimits::default();
    let framed = frame_within(&state, v.flags().plist_format, &limits)?;
    crate::selfcheck::check(&framed, &limits, v, inv, &page_uuids)?;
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
            Tile::Widget(w) => Ok(Value::Dictionary(wire_widget(w))),
            Tile::Opaque(o) => Ok(dict_value(o.raw())),
        }
    }

    /// The items of one page, in the order they go out. A locked page is the source's items. A
    /// page with pins is sorted by cell (P19). Any other page keeps its order.
    fn page(&self, p: &Page) -> Result<Vec<Value>, PayloadError> {
        if p.lock().is_some() {
            return self
                .v
                .fixed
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

    /// An icon as the phone sent it (see [`wire_icon`]). An app from the App Library is already
    /// in the form the inventory gives (P9): validation checks that.
    fn icon(&self, i: &Icon) -> Result<Value, PayloadError> {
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
        Ok(Value::Dictionary(wire_icon(
            i,
            self.v.flags().date_precision,
        )))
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
pub(crate) fn wire_widget(w: &Widget) -> Dictionary {
    let mut d = w.raw().as_dictionary().clone();
    if let WidgetBody::Single {
        unique: None,
        selected: Some(s),
    } = w.body()
        && !d.contains_key("uniqueIdentifier")
    {
        d.insert("uniqueIdentifier".to_owned(), Value::String(s.to_string()));
    }
    d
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
        let good_session = Session::read(&good, grid.clone()).unwrap().0;
        let good_layout = good_session.base().clone();
        let view_only = Session::read(&unknown, grid).unwrap().0.base().clone();
        assert!(view_only.read_only().is_some());

        let lookup = doc("<dict><key>Status</key><string>Complete</string>\
            <key>LookupResult</key><dict><key>x.a</key><dict>\
            <key>CFBundleIdentifier</key><string>x.a</string>\
            <key>ApplicationType</key><string>User</string></dict></dict></dict>");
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
            RawReply::parse(Bytes::from(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">{body}</plist>"
            )))
            .unwrap()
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
            let raw = doc(&format!(
                "<dict><key>Status</key><string>Complete</string>\
                 <key>LookupResult</key><dict>{entries}</dict></dict>"
            ));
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

        #[test]
        fn a_second_copy_of_a_locked_page_app_is_refused() {
            let r = swapped(
                &format!(
                    "<array><array/><array>{}</array><array>{}<string>x.bare</string></array></array>",
                    app("x.a"),
                    app("x.b")
                ),
                &["x.a", "x.b", "x.bare"],
                |base, inv| {
                    base.from_library(inv.library_icon("x.bare").unwrap(), first_page(base))
                        .unwrap()
                },
            );
            assert_eq!(
                r.unwrap_err(),
                PayloadError::SelfCheck(SelfCheckError::Duplicate)
            );
        }

        #[test]
        fn a_dropped_opaque_item_is_refused() {
            let opaque = "<dict><key>elementType</key><string>appPredictions</string>\
                          <key>gridSize</key><string>small</string></dict>";
            let r = swapped(
                &format!(
                    "<array><array/><array>{opaque}{}{}</array></array>",
                    app("x.a"),
                    app("x.b")
                ),
                &["x.a", "x.b"],
                |base, _| {
                    let p = &base.pages()[0];
                    let page = crate::layout::Page::new(
                        p.key(),
                        p.tiles()[1..].to_vec(),
                        crate::layout::Pins::default(),
                    );
                    Layout::new(
                        base.grid().clone(),
                        Arc::new(base.dock().to_vec()),
                        vec![Arc::new(page)],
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
