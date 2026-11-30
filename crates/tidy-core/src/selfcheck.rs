//! The self-check (O§5): the last step of [`build_payload`](crate::build_payload).
//!
//! The framed bytes are parsed with the write limits and decoded with core's own decoder. The
//! result must be the target:
//!
//! 1. the dock, every page and every folder decode to the target's items, and each page puts
//!    them on the same cells with the same pins;
//! 2. every locked page and every opaque item is the source read's entry at the same place, as
//!    read, dates included;
//! 3. the ids on the wire (every `displayIdentifier`, `bundleIdentifier` and bare string, at
//!    any depth) are the ids the target implies;
//! 4. every installed User or System app is on the screen or in `ignored`, and `ignored` names
//!    nothing else;
//! 5. the icon state is in the form SpringBoard keeps unchanged: [`Keep`], rules K1 to K7.
//!
//! Rules 1 to 4 compare the wire with what tidy meant to send. Rule 5 compares it with what the
//! phone keeps: a payload can be exactly the target and still lose an item, a page, a key or an
//! id on the phone. [`validate`](crate::validate()) runs the same [`Keep`] rules on each item,
//! so a refusal names the item where it can.
//!
//! The check does not trust the encoder. It compares with the target, the source read and the
//! inventory. The two item changes a write makes on purpose (a whole-second `iconModDate` on a
//! modeled icon, a `uniqueIdentifier` on a configured widget, P12) come from the same functions
//! the encoder uses, [`wire_icon`] and [`wire_widget`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};

use crate::decode::{DecodeNote, decode_value};
use crate::id::{Cell, DisplayId, ItemId, KeyAlloc};
use crate::inventory::Inventory;
use crate::item::{DockTile, Folder, Icon, Tile};
use crate::layout::{Grid, Layout, Page, Pins, ReadOnly};
use crate::payload::{KeepRule, PageUuid, SelfCheckError, wire_icon, wire_widget};
use crate::place::place_page;
use crate::raw::{RawDict, RawReply, same_repr_value};
use crate::validate::{Validated, phone_cells};
use crate::wire::{DatePrecision, StateForm, WriteLimits};

type Fail = SelfCheckError;

/// The parts of a parsed icon state.
struct Wire<'a> {
    state: &'a Value,
    dock: &'a [Value],
    pages: Vec<&'a [Value]>,
    ignored: Vec<&'a str>,
    uuids: Option<Vec<&'a str>>,
    meta: Option<&'a Dictionary>,
}

/// Check `framed` against `v` (see the module docs).
pub(crate) fn check(
    framed: &Bytes,
    limits: &WriteLimits,
    v: &Validated,
    inv: &Inventory,
    uuids: &[PageUuid],
) -> Result<(), Fail> {
    let (head, _) = framed.split_first_chunk::<4>().ok_or(Fail::Frame)?;
    if usize::try_from(u32::from_be_bytes(*head)) != Ok(framed.len() - 4) {
        return Err(Fail::Frame);
    }
    let reply = RawReply::parse_with(framed.slice(4..), &limits.decode_limits())
        .map_err(|_| Fail::Unparseable)?;
    let Value::Dictionary(request) = reply.value() else {
        return Err(Fail::Frame);
    };
    let command = request.get("command").and_then(Value::as_string);
    if request.len() != 2 || command != Some("setIconState") {
        return Err(Fail::Frame);
    }
    let state = request.get("iconState").ok_or(Fail::Frame)?;
    let wire = split(state, v.flags().state_form)?;

    // 5 first: a state SpringBoard would change is refused whatever else holds.
    let keep = Keep {
        inv,
        web: &v.fixed.web,
        grid: v.grid(),
    };
    keep.state(wire.dock, &wire.pages)
        .map_err(|e| Fail::NotKept(e.rule))?;

    let decoded = decode(&wire, v)?;
    let target = v.target();
    let precision = v.flags().date_precision;

    // 1 and 2: items, cells, pins, locked pages, opaque items.
    if decoded.dock().len() != target.dock().len()
        || !target
            .dock()
            .iter()
            .zip(decoded.dock())
            .all(|(t, w)| same_dock_tile(t, w, precision))
    {
        return Err(Fail::Dock);
    }
    let n = target.pages().len();
    if wire.pages.len() != n || decoded.pages().len() != n {
        return Err(Fail::PageCount);
    }
    check_pin_ids(&wire, target, uuids)?;
    for (i, tp) in target.pages().iter().enumerate() {
        if tp.lock().is_some() {
            let src = v
                .fixed
                .locked
                .get(&tp.key())
                .ok_or(Fail::LockedPage(tp.key()))?;
            let same = src.len() == wire.pages[i].len()
                && src
                    .iter()
                    .zip(wire.pages[i])
                    .all(|(a, b)| same_repr_value(a, b));
            if !same {
                return Err(Fail::LockedPage(tp.key()));
            }
            continue;
        }
        let pins = wire_pins(&wire, uuids, i, tp)?;
        same_page(tp, &decoded.pages()[i], &pins, v, precision)?;
    }
    for key in v.fixed.locked.keys() {
        if !target
            .pages()
            .iter()
            .any(|p| p.key() == *key && p.lock().is_some())
        {
            return Err(Fail::LockedPage(*key));
        }
    }
    check_opaque(v, &decoded)?;

    // 3: ids.
    if wire_ids(&wire) != target_ids(v, precision) {
        return Err(Fail::WireIds);
    }

    // 4: coverage.
    let mut items = Vec::new();
    for list in std::iter::once(wire.dock).chain(wire.pages.iter().copied()) {
        for item in list {
            item_ids(item, &mut items);
        }
    }
    let items: HashSet<&str> = items.into_iter().collect();
    check_ignored(&wire, &items, v, inv)
}

fn split(state: &Value, form: StateForm) -> Result<Wire<'_>, Fail> {
    fn list(v: Option<&Value>) -> Option<&[Value]> {
        v.and_then(Value::as_array).map(Vec::as_slice)
    }
    match (form, state) {
        (StateForm::Dict, Value::Dictionary(d)) => {
            const KNOWN: [&str; 5] = [
                "buttonBar",
                "iconLists",
                "ignored",
                "listUniqueIdentifiers",
                "listMetadata",
            ];
            if d.keys().any(|k| !KNOWN.contains(&k.as_str())) {
                return Err(Fail::Shape);
            }
            let dock = list(d.get("buttonBar")).ok_or(Fail::Shape)?;
            let pages = list(d.get("iconLists"))
                .ok_or(Fail::Shape)?
                .iter()
                .map(|p| p.as_array().map(Vec::as_slice).ok_or(Fail::Shape))
                .collect::<Result<_, _>>()?;
            let ignored = list(d.get("ignored"))
                .ok_or(Fail::Shape)?
                .iter()
                .map(|x| x.as_string().ok_or(Fail::Ignored))
                .collect::<Result<_, _>>()?;
            let uuids = match d.get("listUniqueIdentifiers") {
                None => None,
                Some(v) => Some(
                    list(Some(v))
                        .ok_or(Fail::Shape)?
                        .iter()
                        .map(|x| x.as_string().ok_or(Fail::Shape))
                        .collect::<Result<_, _>>()?,
                ),
            };
            let meta = match d.get("listMetadata") {
                None => None,
                Some(m) => Some(m.as_dictionary().ok_or(Fail::Shape)?),
            };
            Ok(Wire {
                state,
                dock,
                pages,
                ignored,
                uuids,
                meta,
            })
        }
        (StateForm::List, Value::Array(lists)) => {
            let (dock, rest) = lists.split_first().ok_or(Fail::Shape)?;
            let dock = dock.as_array().ok_or(Fail::Shape)?;
            let pages = rest
                .iter()
                .map(|p| p.as_array().map(Vec::as_slice).ok_or(Fail::Shape))
                .collect::<Result<_, _>>()?;
            Ok(Wire {
                state,
                dock,
                pages,
                ignored: Vec::new(),
                uuids: None,
                meta: None,
            })
        }
        _ => Err(Fail::Shape),
    }
}

/// Decode the icon state with the validated grid and a fresh key allocator. The pin keys are not
/// part of the layout model: they are checked on their own, so the note they cause is the only
/// one allowed to make the result view-only.
fn decode(wire: &Wire<'_>, v: &Validated) -> Result<Layout, Fail> {
    let (layout, notes) = decode_value(
        wire.state,
        Arc::new(v.grid().clone()),
        None,
        &mut KeyAlloc::new(),
    )
    .map_err(|_| Fail::Unparseable)?;
    let pin_key_only = notes.iter().all(|n| match n {
        DecodeNote::UnknownTopLevelKey(k) => {
            matches!(&**k, "listUniqueIdentifiers" | "listMetadata")
        }
        DecodeNote::UnknownTopLevelShape => false,
        _ => true,
    });
    match layout.read_only() {
        None => Ok(layout),
        Some(ReadOnly::UnknownTopLevel) if pin_key_only => Ok(layout),
        Some(_) => Err(Fail::ReadOnly),
    }
}

fn same_icon(t: &Icon, w: &Icon, precision: DatePrecision) -> bool {
    t.kind == w.kind && w.raw == RawDict::new(wire_icon(t, precision))
}

fn same_folder(t: &Folder, w: &Folder, precision: DatePrecision) -> bool {
    t.name() == w.name()
        && t.rest() == w.rest()
        && t.pages().len() == w.pages().len()
        && t.pages().iter().zip(w.pages()).all(|(a, b)| {
            a.len() == b.len()
                && a.icons()
                    .zip(b.icons())
                    .all(|(x, y)| same_icon(x, y, precision))
        })
}

fn same_dock_tile(t: &DockTile, w: &DockTile, precision: DatePrecision) -> bool {
    match (t, w) {
        (DockTile::Icon(a), DockTile::Icon(b)) => same_icon(a, b, precision),
        (DockTile::Folder(a), DockTile::Folder(b)) => same_folder(a, b, precision),
        _ => false,
    }
}

fn same_tile(t: &Tile, w: &Tile, precision: DatePrecision) -> bool {
    match (t, w) {
        (Tile::Icon(a), Tile::Icon(b)) => same_icon(a, b, precision),
        (Tile::Folder(a), Tile::Folder(b)) => same_folder(a, b, precision),
        (Tile::Widget(a), Tile::Widget(b)) => *b.raw() == RawDict::new(wire_widget(a)),
        // Unmodeled: exactly as read, dates included.
        (Tile::Opaque(a), Tile::Opaque(b)) => a.raw() == b.raw(),
        _ => false,
    }
}

/// The page ids: one per page and unique when some page has a pin, the ones the caller gave,
/// and `listMetadata` only for those ids. None at all without a pin.
fn check_pin_ids(wire: &Wire<'_>, target: &Layout, uuids: &[PageUuid]) -> Result<(), Fail> {
    let pinned = target.pages().iter().find(|p| !p.pins().is_empty());
    let Some(first) = pinned else {
        return match (&wire.uuids, wire.meta, uuids.is_empty()) {
            (None, None, true) => Ok(()),
            _ => Err(Fail::Shape),
        };
    };
    let bad = Fail::Pins(first.key());
    let (Some(sent), Some(meta)) = (&wire.uuids, wire.meta) else {
        return Err(bad);
    };
    let unique: HashSet<&str> = sent.iter().copied().collect();
    let same = sent.len() == target.pages().len()
        && unique.len() == sent.len()
        && sent.iter().zip(uuids).all(|(a, b)| *a == b.as_str());
    if !same || meta.keys().any(|k| !unique.contains(k.as_str())) {
        return Err(bad);
    }
    Ok(())
}

/// The pins the wire gives page `i`, checked against the target's: same ids, same cells, a
/// 4 x 6 grid.
fn wire_pins(wire: &Wire<'_>, uuids: &[PageUuid], i: usize, tp: &Page) -> Result<Pins, Fail> {
    let bad = Fail::Pins(tp.key());
    let entry = match (wire.meta, uuids.get(i)) {
        (Some(meta), Some(u)) => meta.get(u.as_str()),
        _ => None,
    };
    let Some(entry) = entry else {
        return if tp.pins().is_empty() {
            Ok(Pins::default())
        } else {
            Err(bad)
        };
    };
    let entry = entry.as_dictionary().ok_or(bad)?;
    let int = |k: &str| entry.get(k).and_then(Value::as_unsigned_integer);
    if int("fixedLocationsGridColumns") != Some(4) || int("fixedLocationsGridRows") != Some(6) {
        return Err(bad);
    }
    let fixed = entry
        .get("fixedLocations")
        .and_then(Value::as_dictionary)
        .ok_or(bad)?;
    let mut sent = Vec::with_capacity(fixed.len());
    for (id, cell) in fixed {
        let cell = cell
            .as_unsigned_integer()
            .and_then(|c| u8::try_from(c).ok())
            .and_then(Cell::new)
            .ok_or(bad)?;
        let id = DisplayId::parse(id).map_err(|_| bad)?;
        sent.push((ItemId::Display(id), cell));
    }
    let want: HashSet<(ItemId, Cell)> = tp.pins().iter().cloned().collect();
    let got: HashSet<(ItemId, Cell)> = sent.iter().cloned().collect();
    if sent.len() != tp.pins().len() || want != got {
        return Err(bad);
    }
    Ok(Pins::new(sent))
}

/// The target page and the decoded page hold the same items on the same cells. The target's
/// cells come from [`place_page`], the wire's from the phone's rule over the order sent.
fn same_page(
    tp: &Page,
    wp: &Page,
    pins: &Pins,
    v: &Validated,
    precision: DatePrecision,
) -> Result<(), Fail> {
    let bad = Fail::Page(tp.key());
    let grid = v.grid();
    let want = place_page(grid, tp.tiles(), tp.pins()).map_err(|_| bad)?;
    let order: Vec<usize> = (0..wp.tiles().len()).collect();
    let got = phone_cells(grid, wp.tiles(), pins, &order).ok_or(bad)?;
    let mut want: Vec<(Cell, &Tile)> = want.into_iter().zip(tp.tiles()).collect();
    let mut got: Vec<(Cell, &Tile)> = got.into_iter().zip(wp.tiles()).collect();
    want.sort_by_key(|x| x.0);
    got.sort_by_key(|x| x.0);
    let same = want.len() == got.len()
        && want
            .iter()
            .zip(&got)
            .all(|((ca, a), (cb, b))| ca == cb && same_tile(a, b, precision));
    if same { Ok(()) } else { Err(bad) }
}

/// Every opaque item of the source is, decoded from the wire, on the page of its key at its
/// cell, exactly as read.
fn check_opaque(v: &Validated, decoded: &Layout) -> Result<(), Fail> {
    let target = v.target();
    for ((key, cell), raw) in &v.fixed.opaque {
        let i = target
            .pages()
            .iter()
            .position(|p| p.key() == *key)
            .ok_or(Fail::Opaque)?;
        let wp = &decoded.pages()[i];
        let order: Vec<usize> = (0..wp.tiles().len()).collect();
        let pins = Pins::new(target.pages()[i].pins().iter().cloned().collect::<Vec<_>>());
        let cells = phone_cells(v.grid(), wp.tiles(), &pins, &order).ok_or(Fail::Opaque)?;
        let found = wp
            .tiles()
            .iter()
            .zip(cells)
            .any(|(t, c)| c == *cell && matches!(t, Tile::Opaque(o) if o.raw() == raw));
        if !found {
            return Err(Fail::Opaque);
        }
    }
    Ok(())
}

/// Every `displayIdentifier` and `bundleIdentifier` in a value, at any depth: once per
/// dictionary when both name the same id.
fn deep_ids(v: &Value, out: &mut HashMap<String, usize>) {
    let mut work = vec![v];
    while let Some(v) = work.pop() {
        match v {
            Value::Array(a) => work.extend(a),
            Value::Dictionary(d) => {
                let display = d.get("displayIdentifier").and_then(Value::as_string);
                let bundle = d.get("bundleIdentifier").and_then(Value::as_string);
                for id in display
                    .into_iter()
                    .chain(bundle.filter(|b| Some(*b) != display))
                {
                    *out.entry(id.to_owned()).or_default() += 1;
                }
                work.extend(d.values());
            }
            _ => {}
        }
    }
}

/// Bare strings of an item list and of its folders' pages.
fn bare_ids(items: &[Value], out: &mut HashMap<String, usize>) {
    for v in items {
        match v {
            Value::String(s) => *out.entry(format!("\0{s}")).or_default() += 1,
            Value::Dictionary(d) => {
                if let Some(Value::Array(pages)) = d.get("iconLists") {
                    for p in pages.iter().filter_map(Value::as_array) {
                        bare_ids(p, out);
                    }
                }
            }
            _ => {}
        }
    }
}

fn wire_ids(wire: &Wire<'_>) -> HashMap<String, usize> {
    let mut out = HashMap::new();
    for list in std::iter::once(wire.dock).chain(wire.pages.iter().copied()) {
        for item in list {
            deep_ids(item, &mut out);
        }
        bare_ids(list, &mut out);
    }
    out
}

/// The ids the target implies: its items as they go out, and the locked pages as read.
fn target_ids(v: &Validated, precision: DatePrecision) -> HashMap<String, usize> {
    let mut out = HashMap::new();
    let mut icon = |i: &Icon, out: &mut HashMap<String, usize>| {
        deep_ids(&Value::Dictionary(wire_icon(i, precision)), out);
    };
    let folder = |f: &Folder,
                  out: &mut HashMap<String, usize>,
                  icon: &mut dyn FnMut(&Icon, &mut HashMap<String, usize>)| {
        deep_ids(&Value::Dictionary(f.rest().as_dictionary().clone()), out);
        for i in f.icons() {
            icon(i, out);
        }
    };
    for t in v.target().dock() {
        match t {
            DockTile::Icon(i) => icon(i, &mut out),
            DockTile::Folder(f) => folder(f, &mut out, &mut icon),
        }
    }
    for p in v.target().pages() {
        if p.lock().is_some() {
            if let Some(items) = v.fixed.locked.get(&p.key()) {
                for item in items {
                    deep_ids(item, &mut out);
                }
                bare_ids(items, &mut out);
            }
            continue;
        }
        for t in p.tiles() {
            match t {
                Tile::Icon(i) => icon(i, &mut out),
                Tile::Folder(f) => folder(f, &mut out, &mut icon),
                Tile::Widget(w) => deep_ids(&Value::Dictionary(wire_widget(w)), &mut out),
                Tile::Opaque(o) => deep_ids(
                    &Value::Dictionary(o.raw().as_dictionary().clone()),
                    &mut out,
                ),
            }
        }
    }
    out
}

/// Every installed User or System app, hidden ones included, is an item on the screen or in
/// `ignored`. `ignored` has no duplicate, no app on the screen, and nothing but such apps and
/// the web items validation let go.
fn check_ignored(
    wire: &Wire<'_>,
    on_screen: &HashSet<&str>,
    v: &Validated,
    inv: &Inventory,
) -> Result<(), Fail> {
    let ignored: HashSet<&str> = wire.ignored.iter().copied().collect();
    if ignored.len() != wire.ignored.len() || ignored.iter().any(|id| on_screen.contains(*id)) {
        return Err(Fail::Ignored);
    }
    let web: HashSet<&str> = v.removed_web.iter().map(DisplayId::as_str).collect();
    let allowed = |id: &str| {
        web.contains(id)
            || inv
                .get(id)
                .is_some_and(crate::inventory::InstalledApp::is_home_eligible)
    };
    if !ignored.iter().all(|id| allowed(id)) {
        return Err(Fail::Ignored);
    }
    let covered = inv.home_eligible(true).all(|a| {
        let id = a.bundle.as_str();
        on_screen.contains(id) || ignored.contains(id)
    });
    if covered {
        Ok(())
    } else {
        Err(Fail::Uncovered)
    }
}

// ---- 5: the form SpringBoard keeps ----------------------------------------------------------

/// Where an item sits: the dock, a page, or a folder page.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Site {
    Dock,
    Page,
    Folder,
}

/// A broken [`Keep`] rule, and the id of the item that broke it when it has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Unkept<'v> {
    pub(crate) rule: KeepRule,
    pub(crate) id: Option<&'v str>,
}

fn unkept<T>(rule: KeepRule, id: Option<&str>) -> Result<T, Unkept<'_>> {
    Err(Unkept { rule, id })
}

/// The form of an icon state that SpringBoard keeps unchanged. A write in any other form is
/// changed by the phone: an item or a page is dropped, a key is lost, an id is reassigned. Each
/// rule names what the fake SpringBoard (`tidy-sim` `apply.rs`) does with a state that breaks
/// it, and the pitfall of `icon-state.md` it guards where one exists. The rules are stricter
/// than the phone where the phone is not known: a false refusal is acceptable, a changed write
/// is not.
///
/// - **K1** Every item of the dock, a page or a folder page is a dictionary or a non-empty
///   string. Anything else is dropped (`MalformedItemDropped`).
/// - **K2** Every item has an id: a bare string is its own id; a dictionary has
///   `displayIdentifier`, else `bundleIdentifier` (P7). Either key, when present, is a
///   non-empty string. Only a folder (P35) and a widget-like item, which SpringBoard keys itself,
///   may have none. An icon without one is dropped (`MalformedItemDropped`).
/// - **K3** No id is an item twice, in the dock, the pages and the folders together, locked
///   pages included. SpringBoard keeps one (`DuplicateDropped`), maybe not the one the user
///   sees (core §2.5).
/// - **K4** Every icon names an installed User or System app that is not hidden or a helper
///   (P4, P11), or a web clip or web app of the source read (P10). Anything else is dropped
///   (`UnknownAppDropped`, `HelperDropped`, `UnknownWebItemDropped`). This holds for every item,
///   not only for an app new to the screen: an app removed between the read and the inventory
///   lookup is dropped too.
/// - **K5** A folder has `listType: folder` and no `iconType` at all: `iconType: folder` makes
///   it vanish (P5), and the phone's handling of any other value is not known, so the key would
///   be lost or worse. A folder is not inside a folder (`NestedFolderDropped`). Its `iconLists`
///   is a non-empty list of pages, each a non-empty list (an empty one is dropped,
///   `EmptyFolderDropped`) of at most `folder_page_slots` items (P16), each an icon.
/// - **K6** A widget-like item (`elementType`, `iconType: custom` or an `elements` list) is on a
///   page, never in a folder or the dock (`MalformedItemDropped`, `DockOverflow`). A single
///   widget's `uniqueIdentifier`, when present, is a non-empty string, and a single widget
///   with `userSelectedElementIdentifier` has one: SpringBoard gives it a new id otherwise and
///   its settings are lost (P12, `WidgetIdReassigned`).
/// - **K7** No page is empty (P17), there are at most `max_pages` pages (P15) and at most
///   `dock_slots` dock items (P16).
pub(crate) struct Keep<'a> {
    pub(crate) inv: &'a Inventory,
    /// Ids of the web clips and web apps of the source read (P10).
    pub(crate) web: &'a HashSet<String>,
    pub(crate) grid: &'a Grid,
}

impl Keep<'_> {
    /// Every rule, K1 to K7, on a whole icon state.
    pub(crate) fn state<'v>(
        &self,
        dock: &'v [Value],
        pages: &[&'v [Value]],
    ) -> Result<(), Unkept<'v>> {
        let shape = dock.len() <= usize::from(self.grid.dock_slots)
            && pages.len() <= usize::from(self.grid.max_pages)
            && pages.iter().all(|p| !p.is_empty());
        if !shape {
            return unkept(KeepRule::PageShape, None);
        }
        let mut ids = Vec::new();
        for item in dock {
            self.item(item, Site::Dock, &mut ids)?;
        }
        for item in pages.iter().copied().flatten() {
            self.item(item, Site::Page, &mut ids)?;
        }
        match repeated_ids(&ids).first() {
            Some(id) => unkept(KeepRule::DuplicateId, Some(id)),
            None => Ok(()),
        }
    }

    /// K1, K2 and K4 to K6 on one item and, for a folder, on its icons. Pushes the item ids to
    /// `ids` for K3.
    pub(crate) fn item<'v>(
        &self,
        v: &'v Value,
        site: Site,
        ids: &mut Vec<&'v str>,
    ) -> Result<(), Unkept<'v>> {
        match v {
            Value::String(s) if !s.is_empty() => {
                ids.push(s);
                self.app(s)
            }
            Value::Dictionary(d) => self.dict(d, site, ids),
            _ => unkept(KeepRule::ItemShape, None),
        }
    }

    /// [`Keep::item`] for a dictionary not wrapped in a [`Value`].
    pub(crate) fn dict<'v>(
        &self,
        d: &'v Dictionary,
        site: Site,
        ids: &mut Vec<&'v str>,
    ) -> Result<(), Unkept<'v>> {
        if is_folder(d) {
            return self.folder(d, site, ids);
        }
        let id = id_of(d)?;
        ids.extend(id);
        if is_widget_like(d) {
            if site != Site::Page {
                return unkept(KeepRule::WidgetPlace, id);
            }
            return single_widget_id(d, id);
        }
        let Some(id) = id else {
            return unkept(KeepRule::ItemId, None);
        };
        if self.web.contains(id) {
            return Ok(());
        }
        let looks_web = d.contains_key("webClipURL")
            || matches!(
                (str_at(d, "displayIdentifier"), str_at(d, "bundleIdentifier")),
                (Some(a), Some(b)) if a != b
            );
        if looks_web {
            return unkept(KeepRule::UnknownWebItem, Some(id));
        }
        self.app(id)
    }

    /// K4 for an app id.
    fn app<'v>(&self, id: &'v str) -> Result<(), Unkept<'v>> {
        match self.inv.get(id) {
            Some(a) if a.is_home_eligible() && !a.is_helper_like() => Ok(()),
            Some(a) if a.is_home_eligible() => unkept(KeepRule::Helper, Some(id)),
            _ => unkept(KeepRule::NotInstalled, Some(id)),
        }
    }

    /// K5, then every rule on each icon of the folder.
    fn folder<'v>(
        &self,
        d: &'v Dictionary,
        site: Site,
        ids: &mut Vec<&'v str>,
    ) -> Result<(), Unkept<'v>> {
        if d.contains_key("iconType") {
            return unkept(KeepRule::FolderIconType, None);
        }
        let slots = usize::from(self.grid.folder_page_slots);
        let pages = match d.get("iconLists") {
            Some(Value::Array(pages)) if site != Site::Folder && !pages.is_empty() => pages,
            _ => return unkept(KeepRule::FolderShape, None),
        };
        for page in pages {
            match page {
                Value::Array(icons) if !icons.is_empty() && icons.len() <= slots => {
                    for icon in icons {
                        self.item(icon, Site::Folder, ids)?;
                    }
                }
                _ => return unkept(KeepRule::FolderShape, None),
            }
        }
        Ok(())
    }
}

/// Ids that are in `ids` more than once, in order of their second appearance (K3). Validation
/// uses it too, on the ids of a whole layout.
pub(crate) fn repeated_ids<'a>(ids: &[&'a str]) -> Vec<&'a str> {
    let mut seen = HashSet::with_capacity(ids.len());
    let mut out = Vec::new();
    for id in ids {
        if !seen.insert(*id) && !out.contains(id) {
            out.push(*id);
        }
    }
    out
}

fn str_at<'v>(d: &'v Dictionary, key: &str) -> Option<&'v str> {
    d.get(key).and_then(Value::as_string)
}

/// The fake SpringBoard's folder test: `listType` or the legacy `iconType` is `folder`.
pub(crate) fn is_folder(d: &Dictionary) -> bool {
    str_at(d, "listType") == Some("folder") || str_at(d, "iconType") == Some("folder")
}

/// The fake SpringBoard's widget test: `elementType`, `iconType: custom` or an `elements` list.
pub(crate) fn is_widget_like(d: &Dictionary) -> bool {
    d.contains_key("elementType")
        || str_at(d, "iconType") == Some("custom")
        || d.get("elements").is_some_and(|e| e.as_array().is_some())
}

/// K2: `displayIdentifier`, else `bundleIdentifier`. A key that is present must be a non-empty
/// string.
fn id_of(d: &Dictionary) -> Result<Option<&str>, Unkept<'_>> {
    let key = |k: &str| match d.get(k) {
        None => Ok(None),
        Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.as_str())),
        Some(_) => unkept(KeepRule::ItemId, None),
    };
    let display = key("displayIdentifier")?;
    let bundle = key("bundleIdentifier")?;
    Ok(display.or(bundle))
}

/// K6 for the id of a single widget (no `elements` list). A stack keeps its own ids.
fn single_widget_id<'v>(d: &'v Dictionary, id: Option<&'v str>) -> Result<(), Unkept<'v>> {
    if d.get("elements").is_some_and(|e| e.as_array().is_some()) {
        return Ok(());
    }
    let text = |k: &str| match d.get(k) {
        None => Some(None),
        Some(Value::String(s)) if !s.is_empty() => Some(Some(())),
        Some(_) => None,
    };
    match (
        text("uniqueIdentifier"),
        text("userSelectedElementIdentifier"),
    ) {
        (Some(Some(())), Some(_)) | (Some(None), Some(None)) => Ok(()),
        _ => unkept(KeepRule::WidgetId, id),
    }
}

/// The ids of one item: its own, or a folder's icons'.
fn item_ids<'v>(v: &'v Value, out: &mut Vec<&'v str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Dictionary(d) if is_folder(d) => {
            for page in d
                .get("iconLists")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                for icon in page.as_array().into_iter().flatten() {
                    item_ids(icon, out);
                }
            }
        }
        Value::Dictionary(d) => {
            out.extend(str_at(d, "displayIdentifier").or_else(|| str_at(d, "bundleIdentifier")));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    //! One test per [`Keep`] rule, on the predicate itself. Each case is the smallest state that
    //! breaks the rule; turning a rule off makes its test fail.

    use std::fmt::Write as _;

    use bytes::Bytes;
    use plist::{Dictionary, Value};

    use super::*;
    use crate::device::RawInventory;
    use crate::inventory::{HelperList, decode_inventory};

    fn doc(body: &str) -> RawReply {
        RawReply::parse(Bytes::from(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">{body}</plist>"
        )))
        .unwrap()
    }

    fn inventory() -> Inventory {
        let mut entries = String::new();
        for (id, extra) in [
            ("x.a", ""),
            ("x.b", ""),
            ("x.c", ""),
            (
                "x.hid",
                "<key>SBAppTags</key><array><string>hidden</string></array>",
            ),
        ] {
            let _ = write!(
                entries,
                "<key>{id}</key><dict><key>CFBundleIdentifier</key><string>{id}</string>\
                 <key>ApplicationType</key><string>User</string>{extra}</dict>"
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

    fn d(pairs: &[(&str, Value)]) -> Value {
        let mut out = Dictionary::new();
        for (k, v) in pairs {
            out.insert((*k).to_owned(), v.clone());
        }
        Value::Dictionary(out)
    }

    fn s(x: &str) -> Value {
        Value::String(x.to_owned())
    }

    fn app(id: &str) -> Value {
        d(&[("bundleIdentifier", s(id)), ("displayIdentifier", s(id))])
    }

    fn folder(pages: Vec<Value>) -> Value {
        d(&[
            ("listType", s("folder")),
            ("iconLists", Value::Array(pages)),
        ])
    }

    fn list(items: Vec<Value>) -> Value {
        Value::Array(items)
    }

    fn widget(extra: &[(&str, Value)]) -> Value {
        let mut pairs = vec![
            ("displayIdentifier", s("x.widget")),
            ("elementType", s("widget")),
            ("gridSize", s("small")),
        ];
        pairs.extend(extra.iter().cloned());
        d(&pairs)
    }

    /// The rule `dock` and `pages` break, if any.
    fn rule(dock: &[Value], pages: &[Vec<Value>]) -> Option<KeepRule> {
        let inv = inventory();
        let web: HashSet<String> = ["x.web".to_owned()].into();
        let grid = Grid::default();
        let keep = Keep {
            inv: &inv,
            web: &web,
            grid: &grid,
        };
        let pages: Vec<&[Value]> = pages.iter().map(Vec::as_slice).collect();
        keep.state(dock, &pages).err().map(|e| e.rule)
    }

    #[test]
    fn a_state_in_the_kept_form_passes() {
        let clip = d(&[
            ("displayIdentifier", s("x.web")),
            ("webClipURL", s("https://example.invalid/")),
        ]);
        let predictions = d(&[
            ("elementType", s("appPredictions")),
            ("gridSize", s("small")),
        ]);
        let configured = widget(&[
            ("uniqueIdentifier", s("cfg")),
            ("userSelectedElementIdentifier", s("cfg")),
        ]);
        let got = rule(
            &[app("x.a")],
            &[vec![
                s("x.b"),
                clip,
                predictions,
                configured,
                folder(vec![list(vec![app("x.c")])]),
            ]],
        );
        assert_eq!(got, None);
    }

    #[test]
    fn k1_an_item_that_is_not_a_dictionary_or_a_non_empty_string() {
        assert_eq!(
            rule(&[], &[vec![Value::Integer(1.into())]]),
            Some(KeepRule::ItemShape)
        );
        assert_eq!(rule(&[], &[vec![s("")]]), Some(KeepRule::ItemShape));
    }

    #[test]
    fn k2_an_item_without_a_usable_id() {
        let none = d(&[("displayName", s("Fake"))]);
        assert_eq!(rule(&[], &[vec![none]]), Some(KeepRule::ItemId));
        let typed = d(&[
            ("bundleIdentifier", s("x.a")),
            ("displayIdentifier", Value::Integer(1.into())),
        ]);
        assert_eq!(rule(&[], &[vec![typed]]), Some(KeepRule::ItemId));
    }

    #[test]
    fn k3_an_id_twice() {
        assert_eq!(
            rule(&[app("x.a")], &[vec![app("x.a")]]),
            Some(KeepRule::DuplicateId)
        );
        let in_folder = folder(vec![list(vec![app("x.a")])]);
        assert_eq!(
            rule(&[], &[vec![s("x.a"), in_folder]]),
            Some(KeepRule::DuplicateId)
        );
    }

    #[test]
    fn k4_an_app_or_web_item_the_phone_would_drop() {
        assert_eq!(
            rule(&[], &[vec![app("x.gone")]]),
            Some(KeepRule::NotInstalled)
        );
        assert_eq!(rule(&[], &[vec![s("x.hid")]]), Some(KeepRule::Helper));
        let web_app = d(&[
            ("bundleIdentifier", s("x.a")),
            ("displayIdentifier", s("x.newweb")),
        ]);
        assert_eq!(rule(&[], &[vec![web_app]]), Some(KeepRule::UnknownWebItem));
    }

    #[test]
    fn k5_a_folder_the_phone_would_change() {
        let mut typed = folder(vec![list(vec![app("x.a")])]);
        typed
            .as_dictionary_mut()
            .unwrap()
            .insert("iconType".to_owned(), s("future"));
        assert_eq!(rule(&[], &[vec![typed]]), Some(KeepRule::FolderIconType));
        let nested = folder(vec![list(vec![folder(vec![list(vec![app("x.a")])])])]);
        let empty_page = folder(vec![list(vec![]), list(vec![app("x.a")])]);
        let no_pages = folder(vec![]);
        let full = folder(vec![list(vec![s("x.a"); 10])]);
        let not_a_list = folder(vec![s("x.a")]);
        for f in [nested, empty_page, no_pages, full, not_a_list] {
            assert_eq!(rule(&[], &[vec![f]]), Some(KeepRule::FolderShape));
        }
    }

    #[test]
    fn k6_a_widget_the_phone_would_move_or_rename() {
        assert_eq!(
            rule(&[widget(&[])], &[vec![app("x.a")]]),
            Some(KeepRule::WidgetPlace)
        );
        let in_folder = folder(vec![list(vec![widget(&[])])]);
        assert_eq!(rule(&[], &[vec![in_folder]]), Some(KeepRule::WidgetPlace));
        for extra in [
            vec![("uniqueIdentifier", Value::Boolean(false))],
            vec![("uniqueIdentifier", s(""))],
            vec![("userSelectedElementIdentifier", s("cfg"))],
            vec![
                ("uniqueIdentifier", s("cfg")),
                ("userSelectedElementIdentifier", Value::Integer(1.into())),
            ],
        ] {
            assert_eq!(
                rule(&[], &[vec![widget(&extra)]]),
                Some(KeepRule::WidgetId),
                "{extra:?}"
            );
        }
        // A stack keeps its own ids (P13).
        let stack = widget(&[
            ("elements", list(vec![])),
            ("userSelectedElementIdentifier", s("e")),
        ]);
        assert_eq!(rule(&[], &[vec![stack]]), None);
    }

    #[test]
    fn k7_pages_and_dock_the_phone_would_cut() {
        assert_eq!(
            rule(&[], &[vec![app("x.a")], vec![]]),
            Some(KeepRule::PageShape)
        );
        let five = ["x.a", "x.b", "x.c", "x.d", "x.e"].map(app);
        assert_eq!(rule(&five, &[]), Some(KeepRule::PageShape));
        let sixteen: Vec<Vec<Value>> = (0..16).map(|_| vec![]).collect();
        assert_eq!(rule(&[], &sixteen), Some(KeepRule::PageShape));
    }

    #[test]
    fn repeated_ids_lists_each_repeat_once() {
        assert_eq!(repeated_ids(&["a", "b", "a", "c", "a", "b"]), ["a", "b"]);
        assert_eq!(repeated_ids(&["a", "b"]), Vec::<&str>::new());
    }
}
