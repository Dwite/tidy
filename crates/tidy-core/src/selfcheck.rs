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
//! 5. the icon state is in the form SpringBoard keeps unchanged: [`Keep`], rules K1 to K9.
//!
//! Rules 1 to 4 compare the wire with what tidy meant to send. Rule 5 compares it with what the
//! phone keeps: a payload can be exactly the target and still lose an item, a page, a key or an
//! id on the phone. [`validate`](crate::validate()) runs the same [`Keep`] rules on each item,
//! so a refusal names the item where it can.
//!
//! Cells the phone keeps are outside the contract (PR 11 rounds 5 and 7, finding 1): on a
//! profile that keeps gaps, a page sent without pins whose icons and order equal an old page
//! keeps that page's old cells (pinned or not); the three iOS profiles compact it. This is the
//! sim's rule (`tidy-sim` `apply.rs`, `build_page`), and the sim's `ideal` profile is the one
//! that keeps gaps. Tidy cannot read pins or gaps (P18), so a draft carries only the pins it
//! adds, and a write carries only the draft's. Rule 1 compares the payload with the draft, and
//! the readback shows the order only, not the cells, so neither can tell the two outcomes
//! apart. Pinning every item on every write would close the gap, but it changes how the phone
//! reflows after an app is deleted (untested), and the user chose normal reflow. The editor and
//! the apply UI must therefore not claim exact cells for such a page.
//!
//! One other change is outside the contract (P25): the phone may hold a web clip that no read shows,
//! and put it on a page after the write, a lone widget's page included (the sim's
//! `stray_web_clips`). Neither the source read nor the inventory can reveal it, so no check
//! before the write can see it. The readback reports it: the comparator names it as
//! `Tolerance::WebClipsAdded` or does not match.
//!
//! The check does not trust the encoder. It compares with the target, the source read and the
//! inventory. The two item changes a write makes on purpose (a whole-second `iconModDate` on a
//! modeled icon, a `uniqueIdentifier` on a configured widget, P12) come from the same functions
//! the encoder uses, [`wire_icon`] and [`wire_widget`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};

use crate::decode::{DecodeNote, Prev, decode_value};
use crate::id::{Cell, DisplayId, ItemId, KeyAlloc};
use crate::inventory::{InstalledApp, Inventory};
use crate::item::{DockTile, Folder, Icon, Tile, opaque_and_rewritten, raw_footing};
use crate::layout::{Grid, Layout, Page, Pins, ReadOnly};
use crate::payload::{KeepRule, PageUuid, SelfCheckError, wire_icon, wire_widget};
use crate::place::{Footing, place_page, placement_provable};
use crate::raw::{RawDict, RawMessage, Volatile, same_repr};
use crate::validate::{Validated, phone_cells};
use crate::wire::{DatePrecision, StateForm, WriteLimits, date_survives_the_write};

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
    // A request is XML or binary: the strict message parse reads both, and refuses any XML a
    // reader could take two ways (CDATA, comments, loose dates; see `RawMessage`).
    let reply = RawMessage::parse_with(framed.slice(4..), &limits.decode_limits())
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
    let target = v.target();
    let n = target.pages().len();
    if wire.pages.len() != n {
        return Err(Fail::PageCount);
    }
    check_pin_ids(&wire, target, uuids)?;
    let pins = target
        .pages()
        .iter()
        .enumerate()
        .map(|(i, tp)| wire_pins(&wire, uuids, i, tp))
        .collect::<Result<Vec<Pins>, Fail>>()?;

    // 5 first: a state SpringBoard would change is refused whatever else holds.
    let keep = Keep {
        inv,
        web: &v.fixed.web,
        grid: v.grid(),
    };
    let seen = keep
        .state(wire.dock, &wire.pages, &pins)
        .map_err(|e| Fail::NotKept(e.rule))?;

    let decoded = decode(&wire, v)?;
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
    if decoded.pages().len() != n {
        return Err(Fail::PageCount);
    }
    for (i, tp) in target.pages().iter().enumerate() {
        if tp.lock().is_some() {
            let src = v
                .fixed
                .locked
                .get(&tp.key())
                .ok_or(Fail::LockedPage(tp.key()))?;
            if !same_repr(src, wire.pages[i], Volatile::Counted) {
                return Err(Fail::LockedPage(tp.key()));
            }
            continue;
        }
        same_page(tp, &decoded.pages()[i], &pins[i], v, precision)?;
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

    // 4: coverage, by the kinds the Keep walk gave each item.
    check_ignored(&wire, &seen, v, inv)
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
        Prev::None,
        &mut KeyAlloc::new(),
    )
    .map_err(|_| Fail::Unparseable)?;
    let pin_key_only = notes.iter().all(|n| match n {
        DecodeNote::UnknownTopLevelKey(k) => {
            matches!(k.as_str(), "listUniqueIdentifiers" | "listMetadata")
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

/// Every installed User or System app, hidden ones included, is an icon on the screen or in
/// `ignored`. Only an icon (an app, an offloaded app, a web clip, a web app) covers an app: a
/// widget or a folder never does, whatever its id spells. `ignored` has no duplicate, no id of
/// any item on the screen, and nothing but such apps and the web items validation let go.
fn check_ignored(
    wire: &Wire<'_>,
    seen: &Seen<'_>,
    v: &Validated,
    inv: &Inventory,
) -> Result<(), Fail> {
    let items: HashSet<&str> = seen.items.iter().copied().collect();
    let on_screen: HashSet<&str> = seen.icons.iter().copied().collect();
    let ignored: HashSet<&str> = wire.ignored.iter().copied().collect();
    if ignored.len() != wire.ignored.len() || ignored.iter().any(|id| items.contains(*id)) {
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
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Unkept<'v> {
    pub(crate) rule: KeepRule,
    pub(crate) id: Option<&'v str>,
}

/// The rule and the id's length: the id is an app's (G17).
impl std::fmt::Debug for Unkept<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Unkept")
            .field("rule", &self.rule)
            .field("id_len", &self.id.map(str::len))
            .finish()
    }
}

fn unkept<T>(rule: KeepRule, id: Option<&str>) -> Result<T, Unkept<'_>> {
    Err(Unkept { rule, id })
}

/// The form of an icon state that SpringBoard keeps unchanged. A write in any other form is
/// changed by the phone: an item or a page is dropped, a key is lost, an id is reassigned, an
/// item moves. Each rule names what the fake SpringBoard (`tidy-sim` `apply.rs`) does with a
/// state that breaks it, and the pitfall of `icon-state.md` it guards where one exists. The
/// rules are stricter than the phone where the phone is not known: a false refusal is
/// acceptable, a changed write is not.
///
/// - **K1** Every item of the dock, a page or a folder page is a dictionary. A bare string is
///   refused too: SpringBoard takes it as an app id (IS, §3.10), but it reads back as a
///   dictionary, so the write is not what the phone keeps. The sim rewrites every string as
///   `{bundleIdentifier, displayIdentifier}` on all four profiles; no profile keeps one.
///   Anything else is dropped (`MalformedItemDropped`).
/// - **K2** Every item has an id: `displayIdentifier`, else `bundleIdentifier` (P7). Either key,
///   when present, is a non-empty string. Only a folder (P35) may have none. An icon without
///   one is dropped (`MalformedItemDropped`).
/// - **K3** No id is an item twice, in the dock, the pages and the folders together, locked
///   pages included. SpringBoard keeps one (`DuplicateDropped`), maybe not the one the user
///   sees (core §2.5). An id names one kind of item: no widget-like item has the id of an
///   installed User or System app. Only an icon covers an installed app (rule 4 of the
///   check), so such a widget would leave its app in `ignored` beside a widget of the same id,
///   and the phone's handling of that is not known. A folder has no id (P35), so no item id is
///   ever a folder's: the self-check, validation and the sim all key a folder apart from items.
/// - **K4** Every icon names an installed User or System app that is not hidden or a helper
///   (P4, P11), or a web clip or web app of the source read (P10). Anything else is dropped
///   (`UnknownAppDropped`, `HelperDropped`, `UnknownWebItemDropped`). This holds for every item,
///   not only for an app new to the screen: an app removed between the read and the inventory
///   lookup is dropped too.
/// - **K5** A folder has `listType: folder` and no `iconType` at all: `iconType: folder` makes
///   it vanish (P5), and the phone's handling of any other value is not known, so the key would
///   be lost or worse. A folder is not inside a folder (`NestedFolderDropped`). Its `iconLists`
///   is a non-empty list of at most `folder_max_pages` pages (the phone's
///   `homeScreenIconFolderMaxPages`), each a non-empty list (an empty one is dropped,
///   `EmptyFolderDropped`) of at most `folder_page_slots` items (P16), each an icon.
/// - **K6** A widget-like item (`elementType`, `iconType: custom` or an `elements` list) is on a
///   page, never in a folder or the dock (`MalformedItemDropped`, `DockOverflow`). It has an
///   explicit id of its own, a non-empty `displayIdentifier`: SpringBoard numbers an id-less
///   widget itself (the sim: `widget:1`, `widget:2`, ...), which can take the id of a later
///   widget, and that one is then dropped as a duplicate. A stack's `elements` is a list of
///   dictionaries, each with a non-empty `uniqueIdentifier`. A single widget's
///   `uniqueIdentifier`, when present, is a non-empty string, and a single widget with
///   `userSelectedElementIdentifier` has one: SpringBoard gives it a new id otherwise and its
///   settings are lost (P12, `WidgetIdReassigned`). A selection is a string that names one of
///   the item's settings ids, and a single widget has both keys, equal, or neither (see
///   `widget_ids`): any other selection reads back changed. No settings id (a stack element's
///   or a single widget's `uniqueIdentifier`) is used twice in the state. An item with only another
///   widget signal (`iconType: widget`, `gridSize`, an `elements` value that is not a list) is
///   refused: the sim takes it for an icon, tidy for a widget, so its size is not known.
///   SpringBoard rewrites the settings keys of every widget-like item
///   ([`WIDGET_KEYS_REWRITTEN`](crate::item::WIDGET_KEYS_REWRITTEN)). Tidy expects that only on
///   a widget it models; an item it cannot model (an `Opaque`, such as `elementType:
///   futureSingle`) goes out as read and must read back as read, so one that carries any of
///   those keys is refused (`OpaqueRewritten`). The sim drops its `uniqueIdentifier`, or a
///   stack's selection on 27.x, with no note.
/// - **K7** No page is empty (P17), there are at most [`Grid::page_cap`] pages (P15: never
///   more than [`DEVICE_MAX_PAGES`](crate::layout::DEVICE_MAX_PAGES), whatever the grid says)
///   and at most `dock_slots` dock items (P16).
/// - **K8** Every page, locked or not, is placed provably: every item has a known footprint,
///   the two placement rules tidy knows give the same cells in the order sent, and a page with
///   a widget-like item holds nothing else, since no device evidence says when SpringBoard
///   moves widgets (P16, P19, P25; see [`placement_provable`], which keeps the P25 evidence as
///   the path to relax this). The sim spills a page that does not fit onto a new page
///   (`PageOverflowSpilled`) and reorders the widgets of a full one (`WidgetsReflowed`).
/// - **K9** Every date, at any depth, is one every form on the write path holds exactly: the
///   XML text, a 100 ns tick (`SystemTime` on Windows, the sim's storage) and the `f64` seconds
///   the phone keeps, that is a whole number of 1/128 s (see `date_survives_the_write`). The
///   sim stores a date on the 100 ns grid, so a date 99 ns past a second read back as the
///   second; a phone rounds to its `f64`. The `iconModDate` of a modeled icon goes out as a
///   whole second (P33); any other date goes out as read and must pass on its own.
///
/// One readback change is tolerated, not refused: SpringBoard may drop a modeled stack's
/// `userSelectedElementIdentifier` (P14, the sim's `StackSelectionReset` on 27.x). It changes
/// which element of the stack shows, an ephemeral choice, not the items, their ids, their
/// cells or any key the layout holds, so tidy keeps sending stacks with a selection and warns
/// (`Warning::StackSelectionMayReset`). The comparator leaves that key out (P14).
pub(crate) struct Keep<'a> {
    pub(crate) inv: &'a Inventory,
    /// Ids of the web clips and web apps of the source read (P10).
    pub(crate) web: &'a HashSet<String>,
    pub(crate) grid: &'a Grid,
}

/// The ids a [`Keep`] walk has seen so far: item ids of every kind (K3), the ids of the icons
/// among them (apps, offloaded apps, web clips, web apps: the only items that cover an installed
/// app) and widget settings ids (K6).
#[derive(Default)]
pub(crate) struct Seen<'v> {
    pub(crate) items: Vec<&'v str>,
    pub(crate) icons: Vec<&'v str>,
    pub(crate) settings: Vec<&'v str>,
}

impl Keep<'_> {
    /// Every rule, K1 to K9, on a whole icon state. `pins[i]` are the pins page `i` goes out
    /// with; a missing entry is no pin. Returns the ids the walk saw, by kind.
    pub(crate) fn state<'v>(
        &self,
        dock: &'v [Value],
        pages: &[&'v [Value]],
        pins: &[Pins],
    ) -> Result<Seen<'v>, Unkept<'v>> {
        let shape = dock.len() <= usize::from(self.grid.dock_slots)
            && pages.len() <= usize::from(self.grid.page_cap())
            && pages.iter().all(|p| !p.is_empty());
        if !shape {
            return unkept(KeepRule::PageShape, None);
        }
        let mut seen = Seen::default();
        for item in dock {
            self.item(item, Site::Dock, &mut seen)?;
        }
        let none = Pins::default();
        for (i, page) in pages.iter().enumerate() {
            for item in *page {
                self.item(item, Site::Page, &mut seen)?;
            }
            self.page(page, pins.get(i).unwrap_or(&none))?;
        }
        if let Some(id) = repeated_ids(&seen.items).first() {
            return unkept(KeepRule::DuplicateId, Some(id));
        }
        if !repeated_ids(&seen.settings).is_empty() {
            return unkept(KeepRule::WidgetId, None);
        }
        Ok(seen)
    }

    /// K8 on one page list, in the order it goes out, with its pins.
    pub(crate) fn page<'v>(&self, items: &'v [Value], pins: &Pins) -> Result<(), Unkept<'v>> {
        let footings: Vec<Footing> = items
            .iter()
            .map(|v| {
                let (shape, widget) = match v {
                    Value::Dictionary(d) => raw_footing(d),
                    // SpringBoard takes a bare string as an app (K1 refuses it on its own).
                    Value::String(_) => (Some(crate::item::Shape::S1x1), false),
                    _ => (None, false),
                };
                let pin = item_id(v)
                    .and_then(|id| DisplayId::parse(id).ok())
                    .and_then(|id| pins.get(&ItemId::Display(id)));
                Footing { shape, widget, pin }
            })
            .collect();
        if placement_provable(self.grid, &footings) {
            Ok(())
        } else {
            unkept(KeepRule::Placement, None)
        }
    }

    /// K1, K2, K4 to K6 and K9 on one item and, for a folder, on its icons. Pushes the item's ids
    /// to `seen` for K3 and K6.
    pub(crate) fn item<'v>(
        &self,
        v: &'v Value,
        site: Site,
        seen: &mut Seen<'v>,
    ) -> Result<(), Unkept<'v>> {
        match v {
            Value::Dictionary(d) => self.dict(d, site, seen),
            Value::String(s) if !s.is_empty() => unkept(KeepRule::ItemShape, Some(s)),
            _ => unkept(KeepRule::ItemShape, None),
        }
    }

    /// [`Keep::item`] for a dictionary not wrapped in a [`Value`].
    pub(crate) fn dict<'v>(
        &self,
        d: &'v Dictionary,
        site: Site,
        seen: &mut Seen<'v>,
    ) -> Result<(), Unkept<'v>> {
        if is_folder(d) {
            // K9 on the folder's own keys; its icons are items of their own.
            if !dates_survive(d.iter().filter(|(k, _)| *k != "iconLists").map(|(_, v)| v)) {
                return unkept(KeepRule::Date, None);
            }
            return self.folder(d, site, seen);
        }
        let id = id_of(d)?;
        if !dates_survive(d.values()) {
            return unkept(KeepRule::Date, id);
        }
        seen.items.extend(id);
        if is_widget_like(d) {
            if site != Site::Page {
                return unkept(KeepRule::WidgetPlace, id);
            }
            // K3: an id names one kind of item. The sim counts a widget as a mention of the app
            // its id spells; whether a phone does is not known.
            if let Some(id) = id
                && self.inv.get(id).is_some_and(InstalledApp::is_home_eligible)
            {
                return unkept(KeepRule::IdKind, Some(id));
            }
            if opaque_and_rewritten(d) {
                return unkept(KeepRule::OpaqueRewritten, id);
            }
            return widget_ids(d, id, seen);
        }
        if raw_footing(d).1 {
            return unkept(KeepRule::Placement, id);
        }
        let Some(id) = id else {
            return unkept(KeepRule::ItemId, None);
        };
        if self.web.contains(id) {
            seen.icons.push(id);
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
        self.app(id)?;
        seen.icons.push(id);
        Ok(())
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
        seen: &mut Seen<'v>,
    ) -> Result<(), Unkept<'v>> {
        if d.contains_key("iconType") {
            return unkept(KeepRule::FolderIconType, None);
        }
        let slots = usize::from(self.grid.folder_page_slots);
        let max_pages = usize::from(self.grid.folder_max_pages);
        let pages = match d.get("iconLists") {
            Some(Value::Array(pages))
                if site != Site::Folder && !pages.is_empty() && pages.len() <= max_pages =>
            {
                pages
            }
            _ => return unkept(KeepRule::FolderShape, None),
        };
        for page in pages {
            match page {
                Value::Array(icons) if !icons.is_empty() && icons.len() <= slots => {
                    for icon in icons {
                        self.item(icon, Site::Folder, seen)?;
                    }
                }
                _ => return unkept(KeepRule::FolderShape, None),
            }
        }
        Ok(())
    }
}

/// K9: every date in `values`, at any depth, survives the write exactly
/// ([`date_survives_the_write`]).
fn dates_survive<'v>(values: impl Iterator<Item = &'v Value>) -> bool {
    let mut work: Vec<&Value> = values.collect();
    while let Some(v) = work.pop() {
        match v {
            Value::Date(d) if !date_survives_the_write(*d) => return false,
            Value::Array(a) => work.extend(a),
            Value::Dictionary(d) => work.extend(d.values()),
            _ => {}
        }
    }
    true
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

/// K6 for the ids of a widget-like item: its own `displayIdentifier`, a stack's element ids and
/// selection, a single widget's settings id. Settings ids go to `seen` (no repeat in the state).
///
/// A selection SpringBoard keeps is a string that names a settings id the item has: one of a
/// stack's element ids, or a single widget's `uniqueIdentifier`. A stack whose selection is not
/// a string, or names no element, reads back without it. A single widget reads back with its
/// settings id as its selection and no `uniqueIdentifier` (P12), so it goes out with both keys
/// equal ([`wire_widget`] adds a missing `uniqueIdentifier`) or with neither: a selection that
/// differs is lost, and a settings id without a selection reads back with one.
fn widget_ids<'v>(
    d: &'v Dictionary,
    id: Option<&'v str>,
    seen: &mut Seen<'v>,
) -> Result<(), Unkept<'v>> {
    let text = |d: &'v Dictionary, k: &str| match d.get(k) {
        None => Ok(None),
        Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.as_str())),
        Some(_) => Err(()),
    };
    let bad = || unkept(KeepRule::WidgetId, id);
    if !matches!(text(d, "displayIdentifier"), Ok(Some(_))) {
        return bad();
    }
    let Ok(selected) = text(d, "userSelectedElementIdentifier") else {
        return bad();
    };
    let (settings, single): (Vec<&'v str>, bool) = if let Some(elements) = d.get("elements") {
        // A stack keeps its own selection (P13); each element needs its id.
        let Value::Array(elements) = elements else {
            return bad();
        };
        let mut ids = Vec::with_capacity(elements.len());
        for e in elements {
            match e.as_dictionary().map(|e| text(e, "uniqueIdentifier")) {
                Some(Ok(Some(u))) => ids.push(u),
                _ => return bad(),
            }
        }
        (ids, false)
    } else {
        match text(d, "uniqueIdentifier") {
            Ok(u) => (u.into_iter().collect(), true),
            Err(()) => return bad(),
        }
    };
    if selected.is_some_and(|s| !settings.contains(&s))
        || single && selected.is_none() && !settings.is_empty()
    {
        return bad();
    }
    seen.settings.extend(settings);
    Ok(())
}

/// The id SpringBoard knows an item of a page list by: `displayIdentifier`, else
/// `bundleIdentifier`. A folder and a bare string have none here (K1 refuses a string).
fn item_id(v: &Value) -> Option<&str> {
    match v {
        Value::Dictionary(d) if !is_folder(d) => {
            str_at(d, "displayIdentifier").or_else(|| str_at(d, "bundleIdentifier"))
        }
        _ => None,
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

    fn doc(body: &str) -> crate::raw::RawMessage {
        crate::raw::RawMessage::parse(Bytes::from(format!(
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
        rule_on(&Grid::default(), dock, pages)
    }

    fn rule_on(grid: &Grid, dock: &[Value], pages: &[Vec<Value>]) -> Option<KeepRule> {
        let inv = inventory();
        let web: HashSet<String> = ["x.web".to_owned()].into();
        let keep = Keep {
            inv: &inv,
            web: &web,
            grid,
        };
        let pages: Vec<&[Value]> = pages.iter().map(Vec::as_slice).collect();
        keep.state(dock, &pages, &[]).err().map(|e| e.rule)
    }

    #[test]
    fn a_state_in_the_kept_form_passes() {
        let clip = d(&[
            ("displayIdentifier", s("x.web")),
            ("webClipURL", s("https://example.invalid/")),
        ]);
        let predictions = d(&[
            ("displayIdentifier", s("x.predictions")),
            ("elementType", s("appPredictions")),
            ("gridSize", s("small")),
        ]);
        let configured = widget(&[
            ("uniqueIdentifier", s("cfg")),
            ("userSelectedElementIdentifier", s("cfg")),
        ]);
        // A widget-like item has a page of its own (K8).
        let got = rule(
            &[app("x.a")],
            &[
                vec![app("x.b"), clip, folder(vec![list(vec![app("x.c")])])],
                vec![predictions],
                vec![configured],
            ],
        );
        assert_eq!(got, None);
    }

    #[test]
    fn k1_an_item_that_is_not_a_dictionary() {
        assert_eq!(
            rule(&[], &[vec![Value::Integer(1.into())]]),
            Some(KeepRule::ItemShape)
        );
        assert_eq!(rule(&[], &[vec![s("")]]), Some(KeepRule::ItemShape));
        // Round 3: a bare app id reads back as a dictionary, so it is refused everywhere.
        assert_eq!(rule(&[], &[vec![s("x.b")]]), Some(KeepRule::ItemShape));
        assert_eq!(rule(&[s("x.b")], &[]), Some(KeepRule::ItemShape));
        let in_folder = folder(vec![list(vec![s("x.c")])]);
        assert_eq!(rule(&[], &[vec![in_folder]]), Some(KeepRule::ItemShape));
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
            rule(&[], &[vec![app("x.a"), in_folder]]),
            Some(KeepRule::DuplicateId)
        );
    }

    #[test]
    fn k4_an_app_or_web_item_the_phone_would_drop() {
        assert_eq!(
            rule(&[], &[vec![app("x.gone")]]),
            Some(KeepRule::NotInstalled)
        );
        assert_eq!(rule(&[], &[vec![app("x.hid")]]), Some(KeepRule::Helper));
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
        let full = folder(vec![list(vec![app("x.a"); 10])]);
        let not_a_list = folder(vec![app("x.a")]);
        for f in [nested, empty_page, no_pages, full, not_a_list] {
            assert_eq!(rule(&[], &[vec![f]]), Some(KeepRule::FolderShape));
        }
    }

    /// Review round 1, finding 2: the phone's `homeScreenIconFolderMaxPages` holds, on a page
    /// and in the dock; at the cap the folder passes.
    #[test]
    fn k5_a_folder_holds_the_grids_folder_page_cap() {
        let two = || folder(vec![list(vec![app("x.a")]), list(vec![app("x.b")])]);
        let capped = |n: u16| Grid {
            folder_max_pages: n,
            ..Grid::default()
        };
        assert_eq!(
            rule_on(&capped(1), &[], &[vec![two()]]),
            Some(KeepRule::FolderShape)
        );
        assert_eq!(
            rule_on(&capped(1), &[two()], &[vec![app("x.c")]]),
            Some(KeepRule::FolderShape)
        );
        assert_eq!(rule_on(&capped(2), &[], &[vec![two()]]), None);
        assert_eq!(rule_on(&capped(2), &[two()], &[vec![app("x.c")]]), None);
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
        // A stack keeps its own selection (P13); each element has its id.
        let member = |u: &str| d(&[("uniqueIdentifier", s(u))]);
        let stack = widget(&[
            ("elements", list(vec![member("e1"), member("e2")])),
            ("userSelectedElementIdentifier", s("e1")),
        ]);
        assert_eq!(rule(&[], &[vec![stack]]), None);
    }

    /// Round 3: every widget-like item has an explicit, non-empty, unique id. The sim numbers
    /// an id-less widget `widget:1`, so a later widget with that id was dropped.
    #[test]
    fn k6_a_widget_without_its_own_id() {
        let id_less = d(&[("elementType", s("widget")), ("gridSize", s("small"))]);
        let named = d(&[
            ("displayIdentifier", s("widget:1")),
            ("elementType", s("widget")),
            ("gridSize", s("small")),
        ]);
        assert_eq!(
            rule(&[], &[vec![id_less, named.clone()]]),
            Some(KeepRule::WidgetId)
        );
        let predictions = d(&[
            ("elementType", s("appPredictions")),
            ("gridSize", s("small")),
        ]);
        assert_eq!(rule(&[], &[vec![predictions]]), Some(KeepRule::WidgetId));
        let empty = d(&[
            ("displayIdentifier", s("")),
            ("elementType", s("widget")),
            ("gridSize", s("small")),
        ]);
        assert_eq!(rule(&[], &[vec![empty]]), Some(KeepRule::ItemId));
        // Stack elements: each a dictionary with a non-empty `uniqueIdentifier`, none repeated.
        let member = |u: Value| d(&[("uniqueIdentifier", u)]);
        for elements in [
            vec![member(s("e1")), d(&[])],
            vec![member(s(""))],
            vec![member(Value::Integer(1.into()))],
            vec![s("e1")],
            vec![member(s("e1")), member(s("e1"))],
        ] {
            let stack = widget(&[("elements", list(elements))]);
            assert_eq!(rule(&[], &[vec![stack]]), Some(KeepRule::WidgetId));
        }
        // A settings id used by two widgets of the state.
        let one = widget(&[("uniqueIdentifier", s("cfg"))]);
        let mut two = named;
        two.as_dictionary_mut()
            .unwrap()
            .insert("uniqueIdentifier".to_owned(), s("cfg"));
        assert_eq!(rule(&[], &[vec![one], vec![two]]), Some(KeepRule::WidgetId));
    }

    /// Round 4: a selection names one of the item's settings ids, and a single widget has both
    /// keys, equal, or neither. Anything else reads back changed.
    #[test]
    fn k6_a_selection_the_phone_would_change() {
        let member = |u: &str| d(&[("uniqueIdentifier", s(u))]);
        let stack = |sel: Value| {
            widget(&[
                ("elements", list(vec![member("e1"), member("e2")])),
                ("userSelectedElementIdentifier", sel),
            ])
        };
        for bad in [
            widget(&[
                ("uniqueIdentifier", s("cfg")),
                ("userSelectedElementIdentifier", s("other")),
            ]),
            widget(&[("uniqueIdentifier", s("cfg"))]),
            stack(s("e3")),
            stack(Value::Boolean(true)),
            stack(s("")),
        ] {
            assert_eq!(
                rule(&[], &[vec![bad.clone()]]),
                Some(KeepRule::WidgetId),
                "{bad:?}"
            );
        }
        for good in [stack(s("e2")), widget(&[])] {
            assert_eq!(rule(&[], &[vec![good.clone()]]), None, "{good:?}");
        }
    }

    /// Round 5: an item tidy cannot model goes out as read, so it may not carry a key the phone
    /// rewrites on a widget-like item. The same keys on a modeled widget pass.
    #[test]
    fn k6_an_opaque_item_with_a_key_the_phone_rewrites() {
        let member = |u: &str| d(&[("uniqueIdentifier", s(u))]);
        let future = |extra: &[(&str, Value)]| {
            let mut pairs = vec![
                ("displayIdentifier", s("x.future")),
                ("elementType", s("futureSingle")),
                ("gridSize", s("small")),
            ];
            pairs.extend(extra.iter().cloned());
            d(&pairs)
        };
        let both = [
            ("uniqueIdentifier", s("x.cfg")),
            ("userSelectedElementIdentifier", s("x.cfg")),
        ];
        let stack = [
            ("elements", list(vec![member("x.e1"), member("x.e2")])),
            ("userSelectedElementIdentifier", s("x.e1")),
        ];
        for bad in [future(&both), future(&stack), future(&both[..1])] {
            assert_eq!(
                rule(&[], &[vec![bad.clone()]]),
                Some(KeepRule::OpaqueRewritten),
                "{bad:?}"
            );
        }
        assert_eq!(rule(&[], &[vec![future(&[])]]), None);
        assert_eq!(rule(&[], &[vec![widget(&both)]]), None);
        assert_eq!(rule(&[], &[vec![widget(&stack)]]), None);
    }

    /// Round 4: an id names one kind of item. The walk sorts ids by kind, and only icons cover
    /// an installed app; a widget whose id is an installed app's, hidden or not, is refused.
    #[test]
    fn k3_ids_by_kind() {
        let inv = inventory();
        let web: HashSet<String> = ["x.web".to_owned()].into();
        let grid = Grid::default();
        let keep = Keep {
            inv: &inv,
            web: &web,
            grid: &grid,
        };
        let clip = d(&[
            ("displayIdentifier", s("x.web")),
            ("webClipURL", s("https://example.invalid/")),
        ]);
        let pages = [
            vec![app("x.b"), clip, folder(vec![list(vec![app("x.c")])])],
            vec![widget(&[])],
        ];
        let pages: Vec<&[Value]> = pages.iter().map(Vec::as_slice).collect();
        let dock = [app("x.a")];
        let seen = keep
            .state(&dock, &pages, &[])
            .unwrap_or_else(|e| panic!("{e:?}"));
        let mut icons = seen.icons.clone();
        icons.sort_unstable();
        assert_eq!(icons, ["x.a", "x.b", "x.c", "x.web"]);
        assert!(seen.items.contains(&"x.widget"));
        for id in ["x.a", "x.hid"] {
            let named = d(&[
                ("displayIdentifier", s(id)),
                ("elementType", s("widget")),
                ("gridSize", s("small")),
            ]);
            assert_eq!(rule(&[], &[vec![named]]), Some(KeepRule::IdKind), "{id}");
        }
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

    /// Round 3: a grid that reports 16 pages still writes at most 15 (P15). The iOS 27.2 sim
    /// dropped the 16th page.
    #[test]
    fn k7_the_page_cap_holds_whatever_the_grid_says() {
        let grid = Grid {
            max_pages: 16,
            ..Grid::default()
        };
        assert_eq!(grid.page_cap(), crate::layout::DEVICE_MAX_PAGES);
        let pages = |n: usize| -> Vec<Vec<Value>> { (0..n).map(|_| vec![app("x.a")]).collect() };
        // One app per page, repeated: the cap is checked before the ids.
        assert_eq!(rule_on(&grid, &[], &pages(16)), Some(KeepRule::PageShape));
        assert_ne!(rule_on(&grid, &[], &pages(15)), Some(KeepRule::PageShape));
    }

    /// Round 3: K8, placement provable on every page, with its pins.
    #[test]
    fn k8_a_page_that_does_not_place_provably() {
        let inv = inventory();
        let web = HashSet::new();
        let grid = Grid::default();
        let keep = Keep {
            inv: &inv,
            web: &web,
            grid: &grid,
        };
        let page = |items: Vec<Value>| keep.page(&items, &Pins::default()).err().map(|e| e.rule);
        let widget = |id: &str, size: &str| {
            d(&[
                ("displayIdentifier", s(id)),
                ("elementType", s("widget")),
                ("gridSize", s(size)),
            ])
        };
        // 25 apps on a 24-cell page: the sim spills the last one onto a new page.
        let apps: Vec<Value> = (0..25).map(|i| app(&format!("x.p{i}"))).collect();
        assert_eq!(page(apps[..24].to_vec()), None);
        assert_eq!(page(apps), Some(KeepRule::Placement));
        // A widget alone on its page places provably, whatever its size.
        for size in ["small", "medium", "large"] {
            assert_eq!(page(vec![widget("w1", size)]), None, "{size}");
        }
        // Unknown size.
        assert_eq!(page(vec![widget("w3", "huge")]), Some(KeepRule::Placement));
        // Round 4: a widget with any other item on its page. Under the sim's P25 rule each of
        // these kept its order (fewer than 20 cells in use, or one widget first); no phone has
        // shown that rule, so each is refused.
        for items in [
            vec![widget("w1", "small"), app("x.a")],
            vec![app("x.a"), widget("w1", "small")],
            vec![widget("w1", "medium"), widget("w2", "medium")],
            vec![
                widget("w1", "small"),
                app("x.a"),
                app("x.b"),
                widget("w2", "medium"),
            ],
        ] {
            assert_eq!(page(items), Some(KeepRule::Placement));
        }
        let mut one = vec![widget("w1", "medium")];
        one.extend((0..12).map(|i| app(&format!("x.p{i}"))));
        assert_eq!(page(one), Some(KeepRule::Placement));
        // Pins: sent in cell order they place; a gap before a pin, or a list out of cell
        // order, places differently under the two rules or reads back reordered.
        let pinned = |cell: u8| {
            Pins::new(vec![(
                ItemId::Display(DisplayId::parse("x.b").unwrap()),
                Cell::new(cell).unwrap(),
            )])
        };
        let pins_rule =
            |items: Vec<Value>, cell: u8| keep.page(&items, &pinned(cell)).err().map(|e| e.rule);
        assert_eq!(pins_rule(vec![app("x.a"), app("x.b"), app("x.c")], 1), None);
        assert_eq!(
            pins_rule(vec![app("x.a"), app("x.b"), app("x.c")], 5),
            Some(KeepRule::Placement)
        );
        assert_eq!(
            pins_rule(vec![app("x.b"), app("x.a")], 1),
            Some(KeepRule::Placement)
        );
        // An item only the core classifier takes for a widget: its size is not known for sure.
        let ambiguous = d(&[("displayIdentifier", s("x.a")), ("gridSize", s("small"))]);
        assert_eq!(rule(&[], &[vec![ambiguous]]), Some(KeepRule::Placement));
    }

    #[test]
    fn repeated_ids_lists_each_repeat_once() {
        assert_eq!(repeated_ids(&["a", "b", "a", "c", "a", "b"]), ["a", "b"]);
        assert_eq!(repeated_ids(&["a", "b"]), Vec::<&str>::new());
    }
}
