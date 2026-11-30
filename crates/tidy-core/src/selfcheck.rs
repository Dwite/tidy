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
//!    any depth) are the ids the target implies, and no id is an item more often than the source
//!    read had it;
//! 4. every installed User or System app is on the screen or in `ignored`, and `ignored` names
//!    nothing else.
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
use crate::layout::{Layout, Page, Pins, ReadOnly};
use crate::payload::{PageUuid, SelfCheckError, wire_icon, wire_widget};
use crate::place::place_page;
use crate::raw::{RawDict, RawReply, same_repr_value};
use crate::validate::{Validated, count_item_ids, phone_cells};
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
    if wire.pages.len() != n
        || decoded.pages().len() != n
        || wire.pages.iter().any(|p| p.is_empty())
    {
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
    let mut items = HashMap::new();
    for list in std::iter::once(wire.dock).chain(wire.pages.iter().copied()) {
        count_item_ids(list, &mut items);
    }
    for (id, count) in &items {
        if *count > 1 && *count > v.fixed.item_counts.get(id).copied().unwrap_or(0) {
            return Err(Fail::Duplicate);
        }
    }

    // 4: coverage.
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
    on_screen: &HashMap<String, usize>,
    v: &Validated,
    inv: &Inventory,
) -> Result<(), Fail> {
    let ignored: HashSet<&str> = wire.ignored.iter().copied().collect();
    if ignored.len() != wire.ignored.len() || ignored.iter().any(|id| on_screen.contains_key(*id)) {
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
        on_screen.contains_key(id) || ignored.contains(id)
    });
    if covered {
        Ok(())
    } else {
        Err(Fail::Uncovered)
    }
}
