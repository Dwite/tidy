//! Payload properties against the fake SpringBoard (O§13: proptest 1, 2, 5, 6, 8).
//!
//! The sim is an independent oracle: it parses the payload with `plist` and applies SpringBoard's
//! documented behaviour. Every case builds a layout from a seeded sim phone, edits it with the
//! core edit ops, validates it, builds the payload, sends it to the sim and decodes what the sim
//! reads back.

#[path = "common/judge.rs"]
mod judge;
#[path = "common/rewrites.rs"]
mod rewrites;
#[path = "common/sim_kit.rs"]
mod sim_kit;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use plist::{Dictionary, Value};
use proptest::prelude::*;
use sim_kit::{
    cut_icon_dates, inventory, is_failure, payload, plan, read, refused_for_placement, send, uuids,
    widgets_alone, with_validator,
};
use tidy_core::{
    Cell, Container, DockTile, Folder, FolderKey, Icon, IconKind, ItemId, Layout, Place,
    PlistFormat, ReadbackPolicy, Session, StateForm, Tile, Tolerance, Validator, Verdict,
    Violation, WidgetBody, WireFlags, WriteFacts, build_payload, place_page,
};
use tidy_sim::fixture::synth;
use tidy_sim::{Quirks, SetNote, SimDevice};

// ---- the oracle: one reply, whole, entry by entry ---------------------------------------------

/// A plist value as the oracle compares it: by representation, as `tidy_core::RawDict::same_repr`
/// does (`raw.rs` `same_repr`; the value form is crate-private, so this is its equivalent, and
/// `the_projection_agrees_with_same_repr` holds them together). A dictionary keeps its key
/// order; reals compare by bit pattern, so `0.0` and `-0.0` differ and a NaN matches the same
/// NaN; integers compare by value; dates, data, strings, booleans and UIDs exactly. `plist`
/// equality is weaker: it ignores key order and compares reals with `==`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum V {
    Dict(Vec<(String, V)>),
    Array(Vec<V>),
    Bool(bool),
    Data(Vec<u8>),
    Date(std::time::SystemTime),
    Int(i128),
    Real(u64),
    String(String),
    Uid(u64),
}

/// Whether the top-level key order of a dictionary counts. Nested dictionaries always keep
/// theirs: each is compared with the one at the same key or index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keys {
    InOrder,
    /// The documented limit (see [`Entry`]): the top-level keys are sorted.
    TopSorted,
}

fn repr(v: &Value) -> V {
    match v {
        Value::Dictionary(d) => dict_repr(d, Keys::InOrder),
        Value::Array(a) => V::Array(a.iter().map(repr).collect()),
        Value::Boolean(b) => V::Bool(*b),
        Value::Data(d) => V::Data(d.clone()),
        Value::Date(d) => V::Date((*d).into()),
        Value::Integer(i) => V::Int(
            i.as_signed()
                .map(i128::from)
                .or_else(|| i.as_unsigned().map(i128::from))
                .expect("an integer is signed or unsigned"),
        ),
        Value::Real(r) => V::Real(r.to_bits()),
        Value::String(s) => V::String(s.clone()),
        Value::Uid(u) => V::Uid(u.get()),
        other => panic!("a value `RawReply::parse` never builds: {other:?}"),
    }
}

fn dict_repr(d: &Dictionary, keys: Keys) -> V {
    let mut out: Vec<(String, V)> = d.iter().map(|(k, v)| (k.clone(), repr(v))).collect();
    if matches!(keys, Keys::TopSorted) {
        out.sort_by(|a, b| a.0.cmp(&b.0));
    }
    V::Dict(out)
}

/// One entry a reply list must hold at its position, compared by representation ([`V`]).
///
/// Key order counts at every depth, with one exception, the documented limit of the sim: the
/// top-level keys of a folder (`listType` and `iconLists` are set again on write) and of a
/// widget (its settings keys are removed and set again, `tidy-sim` `device.rs` `icon_value`).
/// For those `keys` is [`Keys::TopSorted`], and [`check_list`] sorts the top level of the
/// reply's entry at the same position the same way. Their nested dictionaries keep their order.
///
/// The expected side carries the encoder's documented changes ([`Side`]): only the
/// `iconModDate` of an app-like icon on a page that is not locked is cut to a whole second (P33);
/// every other date, and every date of a locked page, goes out as read. A single widget gets its
/// `uniqueIdentifier` (P12), and a widget's settings keys follow the REWRITES table
/// (`common/rewrites.rs`, round 5, finding 3) per profile. The reply is compared as it is.
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    v: V,
    keys: Keys,
}

fn whole(d: &Dictionary, keys: Keys) -> Entry {
    Entry {
        v: dict_repr(d, keys),
        keys,
    }
}

/// Which side an entry is built for.
#[derive(Clone, Copy)]
enum Side {
    /// The draft as the payload sends it. `cut`: the page is not locked, so the `iconModDate`
    /// of an app-like icon goes out cut to a whole second. A single widget with a selection and
    /// no `uniqueIdentifier` gets one equal to the selection (P12, `payload.rs` `wire_widget`).
    Sent { cut: bool },
    /// The draft as the named profile reads it back: as `Sent`, then a widget's settings keys
    /// as the REWRITES table gives them.
    Back { cut: bool, profile: &'static str },
    /// The draft as the read it came from shows it: no change at all.
    Read,
}

impl Side {
    fn cut(self) -> bool {
        matches!(
            self,
            Side::Sent { cut: true } | Side::Back { cut: true, .. }
        )
    }
}

/// The name of the named profile `q` is, for the REWRITES table. `ios27_0` and `ios27_2` share
/// their quirks, so the table must give every profile with these quirks the same rows.
fn profile_name(q: &Quirks) -> &'static str {
    let names: Vec<&'static str> = Quirks::profiles()
        .into_iter()
        .filter(|(_, p)| p == q)
        .map(|(n, _)| n)
        .collect();
    let [first, rest @ ..] = names.as_slice() else {
        panic!("the sim runs no named profile: {q:?}");
    };
    for n in rest {
        for class in [rewrites::Class::Single, rewrites::Class::Stack] {
            assert_eq!(
                rewrites::rules(class, first),
                rewrites::rules(class, n),
                "{first} and {n} share their quirks"
            );
        }
    }
    first
}

/// The id an item has on the wire: its display or bundle id. Decode gives a repeated id an
/// `Anon` id (core §2.5), and the read after a write that kept one copy gives it back its
/// display id, so the model id is used only for an item with no id on the wire.
fn wire_id(id: &ItemId, raw: &Dictionary) -> String {
    raw.get("displayIdentifier")
        .or_else(|| raw.get("bundleIdentifier"))
        .and_then(Value::as_string)
        .map_or_else(|| format!("{id:?}"), str::to_owned)
}

/// The dictionary icon `i` goes out as on `side`.
fn icon_dict(i: &Icon, side: Side) -> Dictionary {
    let mut raw = Value::Dictionary(i.raw().as_dictionary().clone());
    if side.cut() && !matches!(i.kind(), IconKind::Unknown) {
        cut_icon_dates(&mut raw);
    }
    raw.into_dictionary().expect("a dictionary")
}

/// The folder `f` as a read shows it, top level in any order (see [`Entry`]): the phone's own
/// keys (`rest`), `listType`, a custom name as `displayName`, and its pages as `iconLists`.
/// Decode cut an `iconType` of `"folder"` from `rest` (P5), and the encoder sends none.
fn folder_dict(f: &Folder, side: Side) -> Dictionary {
    let mut d = f.rest().as_dictionary().clone();
    d.insert("listType".to_owned(), Value::from("folder"));
    if let tidy_core::FolderName::Custom(name) = f.name() {
        d.insert("displayName".to_owned(), Value::from(name.as_str()));
    }
    let pages = f
        .pages()
        .iter()
        .map(|p| {
            Value::Array(
                p.icons()
                    .map(|i| Value::Dictionary(icon_dict(i, side)))
                    .collect(),
            )
        })
        .collect();
    d.insert("iconLists".to_owned(), Value::Array(pages));
    d
}

/// The widget `w` as the payload sends it: with the `uniqueIdentifier` the encoder adds (P12).
fn sent_widget(w: &tidy_core::Widget) -> Dictionary {
    let mut d = w.raw().as_dictionary().clone();
    if let WidgetBody::Single {
        unique: None,
        selected: Some(s),
    } = w.body()
        && !d.contains_key(rewrites::UNIQUE)
    {
        d.insert(
            rewrites::UNIQUE.to_owned(),
            Value::String(s.as_str().to_owned()),
        );
    }
    d
}

/// `sent` as `profile` reads it back, per the REWRITES table. Its top-level order is the sim's.
fn widget_back(sent: &Dictionary, profile: &str) -> Dictionary {
    use rewrites::{SELECTED, UNIQUE, Want};
    let (unique, selected) = rewrites::settings_back(sent, profile);
    let mut out: Dictionary = sent
        .iter()
        .filter(|(k, _)| *k != UNIQUE && *k != SELECTED)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(u) = unique {
        out.insert(UNIQUE.to_owned(), Value::String(u.to_owned()));
    }
    match selected {
        Some(Want::Is(s)) => {
            out.insert(SELECTED.to_owned(), Value::String(s.to_owned()));
        }
        // The encoder gives every single widget with a selection its `uniqueIdentifier`, so
        // the phone never makes one up for a draft; if it must, no read can be predicted.
        Some(Want::New) => panic!("{profile} makes up a new {SELECTED} for {sent:?}"),
        None => {}
    }
    out
}

/// The entry tile `t` is on `side`.
fn entry(t: &Tile, side: Side) -> Entry {
    match t {
        Tile::Icon(i) => whole(&icon_dict(i, side), Keys::InOrder),
        Tile::Folder(f) => whole(&folder_dict(f, side), Keys::TopSorted),
        Tile::Widget(w) => {
            let sent = sent_widget(w);
            let raw = match side {
                Side::Read => w.raw().as_dictionary().clone(),
                Side::Sent { .. } => sent,
                Side::Back { profile, .. } => widget_back(&sent, profile),
            };
            whole(&raw, Keys::TopSorted)
        }
        Tile::Opaque(o) => whole(o.raw().as_dictionary(), Keys::InOrder),
    }
}

fn dock_entry(t: &DockTile, side: Side) -> Entry {
    match t {
        DockTile::Icon(i) => whole(&icon_dict(i, side), Keys::InOrder),
        DockTile::Folder(f) => whole(&folder_dict(f, side), Keys::TopSorted),
    }
}

/// The entries of page `p` in the order a read shows them: model order, or, on a page with
/// pins, the order of the cells `place_page` gives them under `grid` (P19: such a page goes out
/// and reads back in cell order).
fn page_entries(
    grid: &tidy_core::Grid,
    p: &tidy_core::Page,
    side: Side,
) -> Result<Vec<Entry>, String> {
    let entries = p.tiles().iter().map(|t| entry(t, side));
    if p.pins().is_empty() {
        return Ok(entries.collect());
    }
    let cells = place_page(grid, p.tiles(), p.pins())
        .map_err(|e| format!("the draft does not place: {e:?}"))?;
    let mut by_cell: Vec<(u8, Entry)> = cells.iter().map(|c| c.get()).zip(entries).collect();
    by_cell.sort_by_key(|(c, _)| *c);
    Ok(by_cell.into_iter().map(|(_, e)| e).collect())
}

/// What a write of a target must leave (see [`expect`]).
struct Expected {
    /// The reply, list by list in reply order: the dock, then each page.
    lists: Vec<Vec<Entry>>,
    /// Each page of the sim: a read shows the order only (P18).
    pages: Vec<Cells>,
}

/// Where the sim holds the items of one page, and its pins.
#[derive(Debug)]
struct Cells {
    /// Item key and cell, sorted.
    at: Vec<(CellKey, u8)>,
    pins: BTreeMap<String, u8>,
}

/// What the sim must leave after a write of `expected`, with `before` its pages before the
/// write, modulo the documented limits, each one a transform of the expected side:
///
/// - the reply is the target's entries ([`Entry`]): the dock, then each page, in the order sent;
///   a page with pins in cell order (P19). Round 3: no other reorder is tolerated,
///   `WidgetsReflowed` (P25) included: K8 refuses a page the sim would reorder;
/// - the sim puts every item, pinned or not, on the cell `place_page` gives it and holds the
///   draft's pins, except on a page the documented limit covers ([`kept_cells`]): there it holds
///   exactly the old page's cells and pins (round 5, finding 2);
/// - a locked page went out as read: `locked(i, page)` checks locked page `i` of `expected`
///   against the caller's source, or refuses.
fn expect(
    expected: &Layout,
    quirks: &Quirks,
    before: &[tidy_sim::Page],
    locked: &dyn Fn(usize, &tidy_core::Page) -> Result<(), String>,
) -> Result<Expected, String> {
    let profile = profile_name(quirks);
    let grid = tidy_core::Grid::default();
    let dock = Side::Back { cut: true, profile };
    let mut lists = vec![
        expected
            .dock()
            .iter()
            .map(|t| dock_entry(t, dock))
            .collect(),
    ];
    let mut pages = Vec::new();
    for (i, e) in expected.pages().iter().enumerate() {
        // A locked page went out as read: no date of it is cut.
        let side = Side::Back {
            cut: e.lock().is_none(),
            profile,
        };
        if e.lock().is_some() {
            locked(i, e)?;
        }
        lists.push(page_entries(&grid, e, side).map_err(|m| format!("page {i}: {m}"))?);
        pages.push(match kept_cells(e, profile, before) {
            Some(old) => Cells {
                at: sorted(old.slots.iter().map(|s| (sim_key(&s.icon), s.cell))),
                pins: old.pins.clone(),
            },
            None => placed(e).map_err(|m| format!("page {i}: {m}"))?,
        });
    }
    Ok(Expected { lists, pages })
}

fn sorted(at: impl Iterator<Item = (CellKey, u8)>) -> Vec<(CellKey, u8)> {
    let mut at: Vec<_> = at.collect();
    at.sort();
    at
}

/// Every tile of `e` on the cell `place_page` gives it, and the draft's pins.
fn placed(e: &tidy_core::Page) -> Result<Cells, String> {
    let cells = place_page(&tidy_core::Grid::default(), e.tiles(), e.pins())
        .map_err(|e| format!("the draft does not place: {e:?}"))?;
    Ok(Cells {
        at: sorted(
            e.tiles()
                .iter()
                .map(core_key)
                .zip(cells.iter().map(|c| c.get())),
        ),
        pins: draft_pins(e),
    })
}

/// The oracle. Whether `reply`, a read after the write in the list form, and `sim`, the sim's
/// pages after the write, are what `want` says. Every list of the reply is compared whole, entry
/// by entry in reply order ([`check_list`]), and every page of the sim cell by cell
/// ([`check_cells`]). The P25 clip is the one exclusion on the actual side: the caller takes it
/// out of a copy of this same reply and pages ([`take_out_the_clip`]); nothing is skipped and
/// nothing is read again.
fn check(want: &Expected, reply: &Value, sim: &[tidy_sim::Page]) -> Result<(), String> {
    let lists = reply.as_array().ok_or("the reply is not the list form")?;
    if lists.len() != want.lists.len() {
        return Err(format!(
            "{} lists (the dock and the pages), read back {}",
            want.lists.len(),
            lists.len()
        ));
    }
    for (i, (w, got)) in want.lists.iter().zip(lists).enumerate() {
        let what = match i {
            0 => "the dock".to_owned(),
            n => format!("page {}", n - 1),
        };
        let got = got
            .as_array()
            .ok_or_else(|| format!("{what} is not a list: {got:?}"))?;
        check_list(&what, w, got)?;
    }
    if sim.len() != want.pages.len() {
        return Err(format!(
            "{} pages, the sim holds {}",
            want.pages.len(),
            sim.len()
        ));
    }
    for (i, (w, s)) in want.pages.iter().zip(sim).enumerate() {
        check_cells(w, s).map_err(|m| format!("page {i}: {m}"))?;
    }
    Ok(())
}

/// Whether the reply list `got` is `want`, entry by entry in order.
fn check_list(what: &str, want: &[Entry], got: &[Value]) -> Result<(), String> {
    if want.len() != got.len() {
        return Err(format!(
            "{what}: {} entries, read back {}: {:?}",
            want.len(),
            got.len(),
            raw_ids(got)
        ));
    }
    for (k, (e, g)) in want.iter().zip(got).enumerate() {
        let g = match g {
            Value::Dictionary(d) => dict_repr(d, e.keys),
            other => repr(other),
        };
        if g != e.v {
            return Err(format!(
                "{what}, entry {k} differs:\n want {:#?}\n got  {g:#?}",
                e.v
            ));
        }
    }
    Ok(())
}

/// Whether the sim's page `sim` holds every item on the cell `want` gives it, and its pins.
fn check_cells(want: &Cells, sim: &tidy_sim::Page) -> Result<(), String> {
    let at = sorted(sim.slots.iter().map(|s| (sim_key(&s.icon), s.cell)));
    if at != want.at {
        return Err(format!("cells differ:\n want {:?}\n got  {at:?}", want.at));
    }
    if sim.pins != want.pins {
        return Err(format!(
            "the sim holds pins {:?}, want {:?}",
            sim.pins, want.pins
        ));
    }
    Ok(())
}

/// [`check`] on a write with no locked page and no stray clip: the reply and the sim's pages as
/// they are.
fn same_layout(
    target: &Layout,
    dev: &SimDevice,
    before: &[tidy_sim::Page],
    reply: &Value,
) -> Result<(), String> {
    check_unlocked(target, dev.quirks(), before, reply, &dev.state().pages)
}

/// [`check`] on a write with no locked page.
fn check_unlocked(
    target: &Layout,
    quirks: &Quirks,
    before: &[tidy_sim::Page],
    reply: &Value,
    sim: &[tidy_sim::Page],
) -> Result<(), String> {
    let no_source = |i: usize, _: &tidy_core::Page| {
        Err(format!(
            "page {i} is locked; this check has no source for it"
        ))
    };
    check(&expect(target, quirks, before, &no_source)?, reply, sim)
}

/// The pins of draft page `e` as the sim keys them: wire id to cell. Only an item with a display
/// id can be pinned (`Violation::PinNotPinnable`).
fn draft_pins(e: &tidy_core::Page) -> BTreeMap<String, u8> {
    e.pins()
        .iter()
        .map(|(id, cell)| {
            let ItemId::Display(d) = id else {
                panic!("a pin on an item with no display id passed validation");
            };
            (d.as_str().to_owned(), cell.get())
        })
        .collect()
}

/// The old page whose cells the sim keeps for the draft page `e`. This is the documented limit
/// in the `selfcheck` module docs (PR 11 rounds 5 and 7, finding 1), word for word: "on a
/// profile that keeps gaps, a page sent without pins whose icons and order equal an old page
/// keeps that page's old cells (pinned or not); the three iOS profiles compact it". `tidy-sim`
/// `apply.rs` `build_page` decides it the same way: no pins sent, a profile that keeps gaps
/// (`ideal`, named here, not read from the sim's flag, so the oracle stays apart from the sim),
/// and the first page before the write with the same icon keys in the same order. The
/// page then holds exactly that old page's cells; every other page is checked against
/// `place_page`. An edited page matches no old page and packs, as on the iOS profiles.
fn kept_cells<'a>(
    e: &tidy_core::Page,
    profile: &str,
    before: &'a [tidy_sim::Page],
) -> Option<&'a tidy_sim::Page> {
    if !e.pins().is_empty() || !keeps_gaps(profile) {
        return None;
    }
    let keys: Vec<tidy_sim::IconKey> = e.tiles().iter().map(icon_key).collect();
    before.iter().find(|p| p.keys() == keys)
}

/// Whether the phone of `profile` keeps the gaps of a page sent without pins (`ideal`) or
/// compacts it (the three iOS profiles). By name, never by the sim's flag. A name not listed
/// panics: a new profile needs its rule here before any oracle runs on it.
fn keeps_gaps(profile: &str) -> bool {
    match profile {
        "ideal" => true,
        "ios26_6" | "ios27_0" | "ios27_2" => false,
        other => panic!("keeps_gaps: no rule for profile {other:?}; add one"),
    }
}

/// The key `tidy-sim` matches a page's icons by (`IconKey`): an item's wire id, or a folder's
/// content-derived id, `folder:{displayName}:{member ids}` (P35: a folder has no id).
fn icon_key(t: &Tile) -> tidy_sim::IconKey {
    match t {
        Tile::Folder(f) => {
            let name = match f.name() {
                tidy_core::FolderName::Custom(n) => n.as_str().to_owned(),
                tidy_core::FolderName::Default { .. } => String::new(),
            };
            let members: Vec<String> = f
                .icons()
                .map(|i| wire_id(i.id(), i.raw().as_dictionary()))
                .collect();
            tidy_sim::IconKey::Folder(format!("folder:{name}:{}", members.join(",")))
        }
        other => tidy_sim::IconKey::Item(item_id(other).expect("not a folder")),
    }
}

/// What a tile of a core page and a slot of a sim page are matched by, kind first, as the
/// sim's `IconKey`: an item by its wire id, a folder by its member ids (P35: a folder has no
/// id). An app whose id spells a folder's members never matches the folder.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CellKey {
    Item(String),
    Folder(Vec<String>),
}

/// The wire id of a tile that is not a folder.
fn item_id(t: &Tile) -> Option<String> {
    match t {
        Tile::Folder(_) => None,
        Tile::Icon(i) => Some(wire_id(i.id(), i.raw().as_dictionary())),
        Tile::Widget(w) => Some(wire_id(w.id(), w.raw().as_dictionary())),
        Tile::Opaque(o) => Some(wire_id(o.id(), o.raw().as_dictionary())),
    }
}

fn core_key(t: &Tile) -> CellKey {
    match t {
        Tile::Folder(f) => CellKey::Folder(
            f.icons()
                .map(|i| wire_id(i.id(), i.raw().as_dictionary()))
                .collect(),
        ),
        other => CellKey::Item(item_id(other).expect("not a folder")),
    }
}

fn sim_key(icon: &tidy_sim::Icon) -> CellKey {
    match &icon.kind {
        tidy_sim::IconKind::Folder(pages) => {
            CellKey::Folder(pages.iter().flatten().map(|c| c.id.clone()).collect())
        }
        _ => CellKey::Item(icon.id.clone()),
    }
}

// ---- edits ------------------------------------------------------------------------------------

type Step = (u8, u16, u16, u16);

fn pick<T: Clone>(v: &[T], k: u16) -> Option<T> {
    (!v.is_empty()).then(|| v[usize::from(k) % v.len()].clone())
}

fn containers(l: &Layout) -> Vec<Container> {
    let mut out = vec![Container::Dock];
    out.extend(l.pages().iter().map(|p| Container::Page(p.key())));
    let mut folders = Vec::new();
    for t in l.dock() {
        if let DockTile::Folder(f) = t {
            folders.push(f.key());
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            if let Tile::Folder(f) = t {
                folders.push(f.key());
            }
        }
    }
    out.extend(
        folders
            .into_iter()
            .map(|key| Container::Folder { key, page: 0 }),
    );
    out
}

/// Ids of tiles and folder children, and the folder keys.
fn items(l: &Layout) -> (Vec<ItemId>, Vec<tidy_core::FolderKey>, Vec<ItemId>) {
    let (mut all, mut folders, mut apps) = (Vec::new(), Vec::new(), Vec::new());
    let icon = |i: &Icon, all: &mut Vec<ItemId>, apps: &mut Vec<ItemId>| {
        all.push(i.id().clone());
        if i.is_library_app() {
            apps.push(i.id().clone());
        }
    };
    for t in l.dock() {
        match t {
            DockTile::Icon(i) => icon(i, &mut all, &mut apps),
            DockTile::Folder(f) => {
                folders.push(f.key());
                f.icons().for_each(|i| icon(i, &mut all, &mut apps));
            }
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            match t {
                Tile::Icon(i) => icon(i, &mut all, &mut apps),
                Tile::Folder(f) => {
                    folders.push(f.key());
                    f.icons().for_each(|i| icon(i, &mut all, &mut apps));
                }
                other => all.push(other.id()),
            }
        }
    }
    (all, folders, apps)
}

fn on_screen_apps(l: &Layout) -> BTreeSet<String> {
    let (_, _, apps) = items(l);
    apps.into_iter()
        .filter_map(|id| match id {
            ItemId::Display(d) => Some(d.as_str().to_owned()),
            _ => None,
        })
        .collect()
}

/// Which edit ops a case may use.
#[derive(Clone, Copy)]
struct Allow {
    library: bool,
    pins: bool,
}

const ALL: Allow = Allow {
    library: true,
    pins: true,
};

/// Run random edits. A refused edit changes nothing. An edit that `validate` refuses is undone,
/// as an editor does: the layout the case ends with always validates.
fn edit(
    session: &mut Session,
    v: Option<&mut Validator<'_>>,
    inv: &tidy_core::Inventory,
    allow: Allow,
    steps: &[Step],
) {
    let mut v = v;
    for &(op, a, b, c) in steps {
        let before = session.layout().clone();
        let l = before.clone();
        let op = match op % 9 {
            1 | 2 if !allow.library => 0,
            4 | 5 if !allow.pins => 0,
            n => n,
        };
        let (all, folders, apps) = items(&l);
        let cs = containers(&l);
        let place = |k: u16, idx: u16| {
            pick(&cs, k).map(|container| Place {
                container,
                index: usize::from(idx % 14),
            })
        };
        match op {
            0 => {
                if let (Some(it), Some(to)) = (pick(&all, a), place(b, c)) {
                    let _ = session.move_item(&it, to);
                }
            }
            1 => {
                if let Some(it) = pick(&apps, a) {
                    let _ = session.to_library(&it);
                }
            }
            2 => {
                // Any app off the screen, hidden and helper apps included: SpringBoard drops
                // those from a page (P11), so tidy must refuse them, and the generator offers
                // them.
                let on = on_screen_apps(&l);
                let lib: Vec<String> = inv
                    .home_eligible(true)
                    .filter(|x| !on.contains(x.bundle.as_str()))
                    .map(|x| x.bundle.as_str().to_owned())
                    .collect();
                if let (Some(id), Some(to)) = (pick(&lib, a), place(b, c))
                    && let Some(icon) = inv.library_icon(&id)
                {
                    let _ = session.from_library(icon, to);
                }
            }
            3 => {
                if let Some(k) = pick(&folders, a) {
                    let _ = session.rename_folder(k, &format!("Renamed {b}"));
                }
            }
            4 => {
                let cell = Cell::new(u8::try_from(b % 24).unwrap_or(0));
                if let (Some(it), Some(cell)) = (pick(&all, a), cell) {
                    let _ = session.pin(&it, cell);
                }
            }
            5 => {
                if let Some(it) = pick(&all, a) {
                    let _ = session.unpin(&it);
                }
            }
            6 => {
                if let Some(it) = pick(&all, a) {
                    let _ = session.move_to_new_page(&it, usize::from(b % 4));
                }
            }
            7 => {
                if let Some(k) = pick(&folders, a) {
                    let _ = session.dissolve_folder(k);
                }
            }
            _ => {
                if let (Some(x), Some(y)) = (pick(&apps, a), pick(&apps, b)) {
                    let _ = session.create_folder(&x, &y, &format!("New {c}"));
                }
            }
        }
        if let Some(v) = v.as_deref_mut()
            && v.validate(session.layout()).is_err()
        {
            while session.layout() != &before && session.undo() {}
        }
    }
}

// ---- generators -------------------------------------------------------------------------------

fn profile(ix: usize) -> Quirks {
    [
        Quirks::ios26_6(),
        Quirks::ios27_2(),
        Quirks::ideal(),
        Quirks::ios27_0(),
    ][ix % 4]
        .clone()
}

/// A seeded sim phone. On an even seed each widget-like item has a page of its own: K8 refuses
/// a widget beside any other item (P25), so without such phones few widget cases would land.
fn phone(quirks: &Quirks, seed: u64, pages: usize, folders: usize, widgets: usize) -> SimDevice {
    let mut state = synth(seed, pages, folders, widgets);
    tidy_sim::fixture::add_app_predictions_if(&mut state, quirks);
    if seed.is_multiple_of(2) {
        state = widgets_alone(state);
    }
    SimDevice::new(state, quirks.clone())
}

fn arb_case() -> impl Strategy<Value = (usize, u64, usize, usize, usize, Vec<Step>)> {
    (
        0..4usize,
        any::<u64>(),
        1..=6usize,
        0..=3usize,
        0..=3usize,
        prop::collection::vec(
            (any::<u8>(), any::<u16>(), any::<u16>(), any::<u16>()),
            0..8,
        ),
    )
}

type Case = (usize, u64, usize, usize, usize, Vec<Step>);

/// One agreement case: edit, validate, build, send, read back, compare.
fn agree(case: &Case, flags: WireFlags, allow: Allow, prune: bool) -> Result<(), TestCaseError> {
    let (p, seed, pages, folders, widgets, steps) = case;
    let quirks = profile(*p);
    let mut dev = phone(&quirks, *seed, *pages, *folders, *widgets);
    if prune {
        // Leave only apps that are on the screen: the list form has no `ignored`.
        let placed = dev.state().placed_app_ids();
        dev.state_mut().apps.retain(|id, _| placed.contains(id));
    }
    let src = read(&mut dev);
    let inv = inventory(&dev);
    let mut session = Session::read(
        &src.reply,
        std::sync::Arc::new(tidy_core::Grid::default()),
        &tidy_core::Looks::new(),
    )
    .unwrap()
    .0;
    with_validator(&src, &inv, flags, |v| {
        edit(&mut session, Some(v), &inv, allow, steps);
    });
    let target = session.layout().clone();
    let built = payload(&src, &inv, &target, flags);
    if built.is_err() && refused_for_placement(&src, &inv, &target, flags) {
        return Ok(());
    }
    prop_assert!(built.is_ok(), "{:?}", built.err());
    let built = built.unwrap();
    let before = dev.state().pages.clone();
    let notes = send(&mut dev, &built);
    let bad: Vec<_> = notes.iter().filter(|n| is_failure(n)).collect();
    prop_assert!(
        bad.is_empty(),
        "the sim punished the payload: {bad:?}\n{}",
        shapes(&target)
    );
    let back = read(&mut dev);
    let same = same_layout(&target, &dev, &before, back.reply.value());
    prop_assert!(same.is_ok(), "{}", same.unwrap_err());
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// 8: for random valid plans on each profile, the sim accepts the payload and the next read
    /// decodes to the planned layout, modulo the documented tolerances. No note of a hazard fires.
    #[test]
    fn sim_agreement(case in arb_case()) {
        agree(&case, WireFlags::default(), ALL, false)?;
    }

    /// 8, binary plist: the same, with the request as a binary plist. Dates are whole seconds there
    /// too, so the strict-date oracle passes.
    #[test]
    fn sim_agreement_binary_plist(case in arb_case()) {
        let flags = WireFlags { plist_format: PlistFormat::Binary, ..WireFlags::default() };
        agree(&case, flags, ALL, false)?;
    }

    /// 8, list form: the form a read returns, written back. Only when no app is off the screen
    /// (it carries no `ignored`) and with no pins. Every profile accepts it, because nothing is
    /// left unlisted for P1 to put back.
    #[test]
    fn sim_agreement_list_form(case in arb_case()) {
        let flags = WireFlags { state_form: StateForm::List, ..WireFlags::default() };
        let allow = Allow { library: false, pins: false };
        agree(&case, flags, allow, true)?;
    }

    /// 1: encode(decode(r)) keeps every item value, except the spec §7.2 changes and whole-second
    /// dates. On an unedited layout the payload's items are the read's items.
    #[test]
    fn codec_round_trip((p, seed, pages, folders, widgets, _s) in arb_case()) {
        let mut dev = phone(&profile(p), seed, pages, folders, widgets);
        let src = read(&mut dev);
        let inv = inventory(&dev);
        let built = payload(&src, &inv, src.layout(), WireFlags::default());
        if built.is_err() && refused_for_placement(&src, &inv, src.layout(), WireFlags::default()) {
            return Ok(());
        }
        prop_assert!(built.is_ok(), "{:?}", built.err());
        let built = built.unwrap();
        let mut want = src.reply.value().clone();
        cut_icon_dates(&mut want);
        add_unique_ids(&mut want);
        // By representation: key order at every depth, reals by bit pattern.
        let state = built.state().as_dictionary().unwrap();
        let mut got = vec![state.get("buttonBar").unwrap().clone()];
        got.extend(state.get("iconLists").unwrap().as_array().unwrap().iter().cloned());
        prop_assert_eq!(repr(&Value::Array(got)), repr(&want));
    }

    /// 2: unknown keys and value types survive any sequence of edits on moved items.
    #[test]
    fn unknown_keys_survive_edits((p, seed, pages, folders, widgets, steps) in arb_case()) {
        let mut dev = phone(&profile(p), seed, pages, folders, widgets);
        let src = read(&mut dev);
        let inv = inventory(&dev);
        let mut session = Session::read(&src.reply, std::sync::Arc::new(tidy_core::Grid::default()), &tidy_core::Looks::new()).unwrap().0;
        let source_layout = session.layout().clone();
        let flags = WireFlags::default();
        with_validator(&src, &inv, flags, |v| edit(&mut session, Some(v), &inv, ALL, &steps));
        let built = payload(&src, &inv, session.layout(), flags);
        if built.is_err() && refused_for_placement(&src, &inv, session.layout(), flags) {
            return Ok(());
        }
        prop_assert!(built.is_ok(), "{:?}", built.err());
        let built = built.unwrap();

        // A folder the edits kept has the unknown keys the phone sent. The draft is judged against
        // the read, not against itself: a rename that emptied `rest` would still match its own
        // payload. Folders match by their session key. A folder an edit made has a new one.
        let source_folders = folder_map(&source_layout);
        for (key, now) in folder_map(session.layout()) {
            if let Some(old) = source_folders.get(&key) {
                prop_assert!(
                    now.rest().same_repr(old.rest()),
                    "folder {} changed its unknown keys: {:?}, want {:?}",
                    key.get(),
                    now.rest(),
                    old.rest()
                );
            }
        }

        // Every leaf dictionary of the source, by id, with whole-second dates.
        let mut before = src.reply.value().clone();
        cut_icon_dates(&mut before);
        let mut source_items = HashMap::new();
        collect(&before, &mut source_items);
        let mut after = HashMap::new();
        collect(built.state(), &mut after);
        let target = leaf_raws(session.layout());
        for (id, dict) in &after {
            let want = target.get(id);
            prop_assert!(want.is_some(), "{} is in the payload but not in the target", id);
            let want = want.unwrap();
            // By representation: key order at every depth, reals by bit pattern.
            let same = |d: &Dictionary| dict_repr(&dict_without(d), Keys::InOrder) == dict_repr(want, Keys::InOrder);
            prop_assert!(same(dict), "item {} changed: {:?}, want {:?}", id, dict, want);
            // An item the edits never made new carries all the keys the phone sent. Only an app
            // that went to the library and came back is made fresh, from the inventory (P9).
            if let Some(old) = source_items.get(id)
                && !same(old)
            {
                prop_assert!(want.len() <= 2, "{} lost keys: {:?}", id, want);
            }
        }
        // And every item of the target is in the payload.
        for id in target.keys() {
            prop_assert!(after.contains_key(id), "{} went missing", id);
        }
    }

    /// 5: the payload partition. `ignored` and the apps on screen do not overlap, and together they
    /// cover every installed User or System app. Checked against the sim's own app table and the
    /// payload's own pages, not against core's sets.
    #[test]
    fn payload_partition((p, seed, pages, folders, widgets, steps) in arb_case()) {
        let mut dev = phone(&profile(p), seed, pages, folders, widgets);
        let src = read(&mut dev);
        let inv = inventory(&dev);
        let mut session = Session::read(&src.reply, std::sync::Arc::new(tidy_core::Grid::default()), &tidy_core::Looks::new()).unwrap().0;
        let flags = WireFlags::default();
        with_validator(&src, &inv, flags, |v| edit(&mut session, Some(v), &inv, ALL, &steps));
        let built = payload(&src, &inv, session.layout(), flags);
        if built.is_err() && refused_for_placement(&src, &inv, session.layout(), flags) {
            return Ok(());
        }
        prop_assert!(built.is_ok(), "{:?}", built.err());
        let built = built.unwrap();

        let state = built.state().as_dictionary().unwrap();
        let mut on_screen = BTreeSet::new();
        for list in std::iter::once(state.get("buttonBar").unwrap())
            .chain(state.get("iconLists").unwrap().as_array().unwrap())
        {
            app_ids(list, &mut on_screen);
        }
        let ignored: BTreeSet<String> = state
            .get("ignored")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_string().unwrap().to_owned())
            .collect();
        prop_assert_eq!(ignored.len(), built.ignored().len(), "ignored has duplicates");
        prop_assert!(ignored.is_disjoint(&on_screen));
        let eligible: BTreeSet<String> = dev
            .state()
            .apps
            .values()
            .filter(|a| a.kind.is_home_eligible())
            .map(|a| a.bundle.clone())
            .collect();
        let covered: BTreeSet<String> = ignored.union(&on_screen).cloned().collect();
        prop_assert!(eligible.is_subset(&covered), "uncovered: {:?}", eligible.difference(&covered).collect::<Vec<_>>());
        // And ignored holds nothing but eligible apps: no web item, no invented id.
        prop_assert!(ignored.is_subset(&eligible));
    }

    /// 6: a page with pins goes out in cell order (P19), and every pin is in `listMetadata`.
    #[test]
    fn pinned_pages_go_out_in_cell_order(
        (p, seed, pages, folders, widgets, _s) in arb_case(),
        pins in prop::collection::vec((any::<u16>(), 0..24u8), 1..6),
    ) {
        let mut dev = phone(&profile(p), seed, pages, folders, widgets);
        let src = read(&mut dev);
        let inv = inventory(&dev);
        let mut session = Session::read(&src.reply, std::sync::Arc::new(tidy_core::Grid::default()), &tidy_core::Looks::new()).unwrap().0;
        let layout = session.layout().clone();
        for (k, cell) in pins {
            let ids: Vec<ItemId> = layout.pages().iter().flat_map(|pg| pg.tiles().iter().map(Tile::id)).collect();
            if let Some(id) = pick(&ids, k) {
                let _ = session.pin(&id, Cell::new(cell).unwrap());
            }
        }
        let target = session.layout().clone();
        let v = plan(&src, &inv, &target, WireFlags::default());
        // A pin may move an unmodeled item, or give a page cells the two placement rules
        // disagree on: both are refused, never guessed.
        if let Err(r) = &v {
            let only_known = r.violations().iter().all(|x| {
                matches!(x, Violation::OpaqueMoved(_) | Violation::PlacementUnknown(_))
            });
            prop_assert!(only_known, "{}", r);
            return Ok(());
        }
        let built = build_payload(&v.unwrap(), &inv, &mut uuids());
        prop_assert!(built.is_ok(), "{:?}", built.err());
        let built = built.unwrap();
        let state = built.state().as_dictionary().unwrap();
        let lists = state.get("iconLists").unwrap().as_array().unwrap();
        let any_pin = target.pages().iter().any(|pg| !pg.pins().is_empty());
        prop_assert_eq!(built.page_uuids().len(), if any_pin { target.pages().len() } else { 0 });
        for (i, pg) in target.pages().iter().enumerate() {
            if pg.pins().is_empty() {
                continue;
            }
            let cells = place_page(&tidy_core::Grid::default(), pg.tiles(), pg.pins()).unwrap();
            let mut order: Vec<usize> = (0..pg.tiles().len()).collect();
            order.sort_by_key(|&t| cells[t]);
            let want: Vec<String> = order
                .iter()
                .map(|&t| match pg.tiles()[t].id() {
                    ItemId::Display(d) => d.as_str().to_owned(),
                    // A folder has no id on the wire.
                    _ => String::new(),
                })
                .collect();
            let got: Vec<String> = lists[i].as_array().unwrap().iter().map(id_of).collect();
            prop_assert_eq!(got, want);
            // listMetadata names exactly this page's pins.
            let uuid = built.page_uuids()[i].as_str();
            let fixed = state
                .get("listMetadata").unwrap().as_dictionary().unwrap()
                .get(uuid).unwrap().as_dictionary().unwrap()
                .get("fixedLocations").unwrap().as_dictionary().unwrap();
            prop_assert_eq!(fixed.len(), pg.pins().len());
        }
    }
}

/// Cells per tile of each page, for a failure message.
fn shapes(l: &Layout) -> String {
    l.pages()
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let cells: Vec<u8> = p.tiles().iter().map(|t| t.cells().unwrap_or(0)).collect();
            format!("page {i}: {cells:?} pins {}", p.pins().len())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The spec §7.2 change the codec makes to a read: a configured single widget gets a
/// `uniqueIdentifier` equal to its `userSelectedElementIdentifier` (P12).
fn add_unique_ids(read: &mut Value) {
    let Value::Array(lists) = read else { return };
    for list in lists.iter_mut().filter_map(Value::as_array_mut) {
        for item in list.iter_mut().filter_map(Value::as_dictionary_mut) {
            let widget = item.get("elementType").and_then(Value::as_string) == Some("widget");
            let selected = item
                .get("userSelectedElementIdentifier")
                .and_then(Value::as_string)
                .map(str::to_owned);
            if let (true, Some(s), false, false) = (
                widget,
                selected,
                item.contains_key("elements"),
                item.contains_key("uniqueIdentifier"),
            ) {
                item.insert("uniqueIdentifier".to_owned(), Value::String(s));
            }
        }
    }
}

// ---- helpers over raw plist values -----------------------------------------------------------

fn id_of(v: &Value) -> String {
    let Some(d) = v.as_dictionary() else {
        return String::new();
    };
    d.get("displayIdentifier")
        .or_else(|| d.get("bundleIdentifier"))
        .and_then(Value::as_string)
        .unwrap_or_default()
        .to_owned()
}

/// Every leaf dictionary by id: apps, web items, widgets. Folders recurse and keep no entry.
fn collect(v: &Value, out: &mut HashMap<String, Dictionary>) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| collect(x, out)),
        Value::Dictionary(d) if d.contains_key("iconLists") && d.get("listType").is_some() => {
            collect(d.get("iconLists").unwrap(), out);
        }
        Value::Dictionary(d) if d.contains_key("buttonBar") => {
            collect(d.get("buttonBar").unwrap(), out);
            collect(d.get("iconLists").unwrap(), out);
        }
        Value::Dictionary(d) => {
            let id = id_of(v);
            if !id.is_empty() {
                out.insert(id, d.clone());
            }
        }
        _ => {}
    }
}

/// Every folder of a layout by its session key, the dock's and the pages'.
fn folder_map(l: &Layout) -> HashMap<FolderKey, &Folder> {
    let dock = l.dock().iter().filter_map(|t| match t {
        DockTile::Folder(f) => Some(f),
        DockTile::Icon(_) => None,
    });
    let pages = l
        .pages()
        .iter()
        .flat_map(|p| p.tiles())
        .filter_map(|t| match t {
            Tile::Folder(f) => Some(f),
            _ => None,
        });
    dock.chain(pages).map(|f| (f.key(), f)).collect()
}

/// The leaf dictionaries of a layout by display id, with whole-second dates and without
/// `uniqueIdentifier`. Folders have no id and add none.
fn leaf_raws(l: &Layout) -> HashMap<String, Dictionary> {
    let mut out = HashMap::new();
    let mut add = |id: &ItemId, d: &Dictionary| {
        if let ItemId::Display(x) = id {
            out.insert(x.as_str().to_owned(), dict_without(d));
        }
    };
    let folder = |f: &Folder, add: &mut dyn FnMut(&ItemId, &Dictionary)| {
        f.icons().for_each(|i| add(i.id(), i.raw().as_dictionary()));
    };
    for t in l.dock() {
        match t {
            DockTile::Icon(i) => add(i.id(), i.raw().as_dictionary()),
            DockTile::Folder(f) => folder(f, &mut add),
        }
    }
    for t in l.pages().iter().flat_map(|p| p.tiles()) {
        match t {
            Tile::Icon(i) => add(i.id(), i.raw().as_dictionary()),
            Tile::Folder(f) => folder(f, &mut add),
            Tile::Widget(w) => add(w.id(), w.raw().as_dictionary()),
            Tile::Opaque(o) => add(o.id(), o.raw().as_dictionary()),
        }
    }
    out
}

fn normalized(d: &Dictionary, strip: &[&str]) -> Dictionary {
    let mut d = d.clone();
    for k in strip {
        d.remove(k);
    }
    d
}

/// A single widget gets its `uniqueIdentifier` in the payload. A source widget has none.
fn dict_without(d: &Dictionary) -> Dictionary {
    let mut v = Value::Array(vec![Value::Dictionary(normalized(
        d,
        &["uniqueIdentifier"],
    ))]);
    cut_icon_dates(&mut v);
    match v {
        Value::Array(mut a) => a
            .pop()
            .and_then(Value::into_dictionary)
            .expect("a dictionary"),
        _ => unreachable!(),
    }
}

/// Ids of app and offloaded icons in a list or folder, for the partition check.
fn app_ids(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| app_ids(x, out)),
        Value::Dictionary(d) => {
            if d.get("listType").and_then(Value::as_string) == Some("folder") {
                if let Some(l) = d.get("iconLists") {
                    app_ids(l, out);
                }
                return;
            }
            let widgety = d.contains_key("elementType")
                || d.contains_key("gridSize")
                || d.contains_key("webClipURL");
            let web_app = matches!(
                (d.get("bundleIdentifier"), d.get("displayIdentifier")),
                (Some(a), Some(b)) if a != b
            );
            if !widgety && !web_app {
                out.insert(id_of(v));
            }
        }
        _ => {}
    }
}

// ---- the self-check property -----------------------------------------------------------------

/// What a real read, or the phone between the read and the write, can carry that the synthetic
/// phone does not make itself. Every twist is something SpringBoard (the sim) would normalize:
/// drop an item, a page or a key, or reassign an id. None is filtered out: a case either ends in
/// a refusal or lands byte-exact.
#[derive(Clone, Copy, Debug)]
#[allow(clippy::struct_excessive_bools)] // independent twists, each drawn on its own
struct Twist {
    /// Write one app of a page as a bare string: the page is locked.
    bare: Option<u16>,
    /// Give a folder on that locked page the legacy `iconType: folder` marker (P5).
    legacy: bool,
    /// Give the app predictions item a fractional `futureDate` and arrays nested this deep.
    future: Option<u8>,
    /// After the edits, drop this page through `Layout::new`.
    drop_page: Option<u16>,
    /// After the edits, drop the first opaque item through `Layout::new`.
    drop_opaque: bool,
    /// Copy an app to the end of another page (or its own): the source repeats an id.
    dup: Option<(u16, u16)>,
    /// Break the id of an app: 0 remove both ids, 1 an integer item, 2 an empty bare string,
    /// 3 an integer `displayIdentifier`.
    no_id: Option<(u16, u8)>,
    /// Put an empty page first in a folder (on the locked page when there is one).
    empty_subpage: Option<u16>,
    /// An unknown `iconType`: 0 on a folder, 1 on an app.
    icon_type: Option<(u16, u8)>,
    /// A single widget's `uniqueIdentifier`: 0 `false`, 1 empty, 2 an integer.
    unique: Option<u8>,
    /// The inventory moves on after the read: 0 an app on the screen is removed, 1 a new app is
    /// installed.
    drift: Option<(u16, u8)>,
    /// An app gets an `ApplicationType` the allowlist does not know.
    app_type: Option<u16>,
    /// Round 3: an id-less small widget, then a small widget with id `widget:1`, at the end of
    /// a page. The sim numbers the first `widget:1` and drops the second.
    id_less_widget: Option<u16>,
    /// Round 3: this many newly installed apps (as dictionaries) at the end of a page, after an
    /// optional medium stack: a full page with widgets (P25) or one over the grid (it spills).
    crowd: Option<(u16, u8, bool)>,
    /// Round 5: the phone holds a web clip that no read shows (P25). The 27.x profiles put it on
    /// the first page with a free cell after a write.
    unreported_clip: bool,
    /// PR 12 review round 2, finding 2: a phone with no widget-like item and spare apps in the
    /// library; after the edits every page takes apps until it is full ([`fill_pages`]), and the
    /// phone holds the unreported clip. On a profile that places the clip no page has room for
    /// it, so the no-room branch of the P25 oracle runs.
    fill: bool,
    /// The phone holds a page of 1x1 items with a gap: from item `k` on, every item sits this
    /// many cells later. A read shows the order only (P18).
    gaps: Option<(u16, u8)>,
    /// The phone holds a pin (`fixedLocations`) on an app at its cell. No read shows it (P18).
    phone_pin: Option<u16>,
    /// The session decodes with a smaller grid than the phone's metrics give (Display Zoom, say):
    /// 0 folder pages of 4, 1 five rows, 2 four rows. A page or a folder page over it is locked
    /// (P16) and goes out as read; validation checks the phone's grid, so it may land. Every
    /// other lock reason is one the self-check refuses under any grid (see
    /// `refuse_or_land_on_every_profile`).
    tight: Option<u8>,
}

fn rare<T: std::fmt::Debug>(s: impl Strategy<Value = T>) -> impl Strategy<Value = Option<T>> {
    prop::option::weighted(0.12, s)
}

fn arb_twist() -> impl Strategy<Value = Twist> {
    (
        (
            // Round 3: a bare string is always refused (K1), so it is rare now.
            rare(any::<u16>()),
            any::<bool>(),
            prop::option::of(0..40u8),
            prop::option::weighted(0.2, any::<u16>()),
            prop::bool::weighted(0.2),
        ),
        (
            rare((any::<u16>(), any::<u16>())),
            rare((any::<u16>(), 0..4u8)),
            rare(any::<u16>()),
            rare((any::<u16>(), 0..2u8)),
            rare(0..3u8),
            rare((any::<u16>(), 0..2u8)),
            rare(any::<u16>()),
        ),
        (
            rare(any::<u16>()),
            rare((any::<u16>(), 1..26u8, any::<bool>())),
            prop::bool::weighted(0.12),
            prop::bool::weighted(0.1),
        ),
        (
            prop::option::weighted(0.25, (any::<u16>(), 1..9u8)),
            prop::option::weighted(0.25, any::<u16>()),
            prop::option::weighted(0.4, 0..3u8),
        ),
    )
        .prop_map(
            |(
                (bare, legacy, future, drop_page, drop_opaque),
                (dup, no_id, empty_subpage, icon_type, unique, drift, app_type),
                (id_less_widget, crowd, unreported_clip, fill),
                (gaps, phone_pin, tight),
            )| Twist {
                bare,
                legacy,
                future,
                drop_page,
                drop_opaque,
                dup,
                no_id,
                empty_subpage,
                icon_type,
                unique,
                drift,
                app_type,
                id_less_widget,
                crowd,
                unreported_clip,
                fill,
                gaps,
                phone_pin,
                tight,
            },
        )
}

/// The grid the session decodes with under `t` (see `Twist::tight`).
fn decode_grid(t: Twist) -> tidy_core::Grid {
    let g = tidy_core::Grid::default();
    match t.tight {
        Some(0) => tidy_core::Grid {
            folder_page_slots: 4,
            ..g
        },
        Some(1) => tidy_core::Grid { rows: 5, ..g },
        Some(_) => tidy_core::Grid { rows: 4, ..g },
        None => g,
    }
}

/// `gaps` and `phone_pin`, on the phone before the read.
fn twist_cells(dev: &mut SimDevice, t: Twist) {
    let cells = dev.state().grid.cells();
    let state = dev.state_mut();
    if let Some((k, shift)) = t.gaps {
        let flat: Vec<usize> = (0..state.pages.len())
            .filter(|&i| {
                let p = &state.pages[i];
                !p.slots.is_empty()
                    && p.slots.iter().all(|s| {
                        let f = s.icon.footprint();
                        (f.w, f.h) == (1, 1)
                    })
            })
            .collect();
        if let Some(i) = pick(&flat, k) {
            let page = &mut state.pages[i];
            let from = usize::from(k) % page.slots.len();
            let last = usize::from(page.slots.last().expect("not empty").cell);
            if last + usize::from(shift) < cells {
                for slot in &mut page.slots[from..] {
                    slot.cell += shift;
                }
            }
        }
    }
    if let Some(k) = t.phone_pin {
        let apps: Vec<(usize, usize)> = state
            .pages
            .iter()
            .enumerate()
            .flat_map(|(i, p)| {
                p.slots
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.icon.is_app_like())
                    .map(move |(j, _)| (i, j))
            })
            .collect();
        if let Some((i, j)) = pick(&apps, k) {
            let page = &mut state.pages[i];
            let slot = &page.slots[j];
            page.pins.insert(slot.icon.id.clone(), slot.cell);
        }
    }
}

fn str_of<'a>(d: &'a Dictionary, k: &str) -> Option<&'a str> {
    d.get(k).and_then(Value::as_string)
}

fn is_plain_app(v: &Value) -> bool {
    let Some(d) = v.as_dictionary() else {
        return false;
    };
    let ids = (
        str_of(d, "bundleIdentifier"),
        str_of(d, "displayIdentifier"),
    );
    matches!(ids, (Some(a), Some(b)) if a == b)
        && !d.contains_key("elementType")
        && !d.contains_key("gridSize")
        && !d.contains_key("listType")
        && !d.contains_key("webClipURL")
}

fn is_raw_folder(v: &Value) -> bool {
    v.as_dictionary()
        .is_some_and(|d| str_of(d, "listType") == Some("folder"))
}

/// `(page, index)` of every item on a page (`lists[1..]`) that `pred` holds for.
fn spots(lists: &[Value], pred: impl Fn(&Value) -> bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (p, list) in lists.iter().enumerate().skip(1) {
        for (i, v) in list.as_array().into_iter().flatten().enumerate() {
            if pred(v) {
                out.push((p, i));
            }
        }
    }
    out
}

fn item_mut(lists: &mut [Value], (p, i): (usize, usize)) -> &mut Value {
    &mut lists[p].as_array_mut().expect("a page")[i]
}

/// The bundle ids of the plain apps on the pages.
fn plain_app_ids(lists: &[Value]) -> Vec<String> {
    spots(lists, is_plain_app)
        .into_iter()
        .filter_map(|(p, i)| {
            let d = lists[p].as_array()?[i].as_dictionary()?;
            str_of(d, "bundleIdentifier").map(str::to_owned)
        })
        .collect()
}

/// The sim's read with `t` applied, as a fresh read. The phone changes of `t` (`drift`,
/// `app_type`) are made on `dev` after the read, before the inventory lookup.
fn twisted(dev: &mut SimDevice, t: Twist) -> sim_kit::Read {
    twist_cells(dev, t);
    let mut value = sim_kit::read(dev).reply.value().clone();
    let lists = value.as_array_mut().expect("the sim reads the list form");
    let locked_page = twist_bare(lists, t);
    twist_items(lists, t, locked_page);
    twist_round3(dev, lists, t);
    twist_phone(dev, lists, t);
    let mut bytes = Vec::new();
    value.to_writer_binary(&mut bytes).unwrap();
    let reply = tidy_core::RawReply::parse(bytes::Bytes::from(bytes)).unwrap();
    let session = Session::read(
        &reply,
        std::sync::Arc::new(decode_grid(t)),
        &tidy_core::Looks::new(),
    )
    .unwrap()
    .0;
    sim_kit::Read { reply, session }
}

/// `bare`, `legacy` and `future`. Returns the page the bare string locked.
fn twist_bare(lists: &mut [Value], t: Twist) -> Option<usize> {
    let mut locked_page = None;
    if let Some(k) = t.bare {
        let page = 1 + usize::from(k) % (lists.len() - 1).max(1);
        if let Some(items) = lists.get_mut(page).and_then(Value::as_array_mut) {
            let apps: Vec<usize> = (0..items.len())
                .filter(|&i| is_plain_app(&items[i]))
                .collect();
            if let Some(&i) = apps.get(usize::from(k) % apps.len().max(1)) {
                let id = str_of(items[i].as_dictionary().unwrap(), "bundleIdentifier")
                    .unwrap()
                    .to_owned();
                items[i] = Value::String(id);
                locked_page = Some(page);
                if t.legacy
                    && let Some(f) = items
                        .iter_mut()
                        .filter_map(Value::as_dictionary_mut)
                        .find(|d| str_of(d, "listType") == Some("folder"))
                {
                    f.insert("iconType".into(), "folder".into());
                }
            }
        }
    }
    if let Some(depth) = t.future {
        for item in lists
            .iter_mut()
            .filter_map(Value::as_array_mut)
            .flatten()
            .filter_map(Value::as_dictionary_mut)
            .filter(|d| str_of(d, "elementType") == Some("appPredictions"))
        {
            item.insert(
                "futureDate".into(),
                Value::Date(plist::Date::from_xml_format("2026-09-01T10:00:02.625Z").unwrap()),
            );
            if depth > 0 {
                let mut nest = Value::Array(Vec::new());
                for _ in 1..depth {
                    nest = Value::Array(vec![nest]);
                }
                item.insert("x-tidy-nest".into(), nest);
            }
        }
    }
    locked_page
}

/// `dup`, `no_id`, `empty_subpage`, `icon_type` and `unique`.
fn twist_items(lists: &mut [Value], t: Twist, locked_page: Option<usize>) {
    if let Some((k, to)) = t.dup {
        let apps = spots(lists, is_plain_app);
        if let Some(at) = pick(&apps, k) {
            let copy = item_mut(lists, at).clone();
            let page = 1 + usize::from(to) % (lists.len() - 1).max(1);
            lists[page].as_array_mut().unwrap().push(copy);
        }
    }
    if let Some((k, how)) = t.no_id {
        let apps = spots(lists, is_plain_app);
        if let Some(at) = pick(&apps, k) {
            let item = item_mut(lists, at);
            match how {
                0 => {
                    let d = item.as_dictionary_mut().unwrap();
                    d.remove("bundleIdentifier");
                    d.remove("displayIdentifier");
                }
                1 => *item = Value::Integer(7.into()),
                2 => *item = Value::String(String::new()),
                _ => {
                    let d = item.as_dictionary_mut().unwrap();
                    d.insert("displayIdentifier".into(), Value::Integer(7.into()));
                }
            }
        }
    }
    if let Some(k) = t.empty_subpage {
        let mut folders = spots(lists, is_raw_folder);
        if let Some(p) = locked_page {
            folders.retain(|at| at.0 == p);
        }
        if let Some(at) = pick(&folders, k)
            && let Some(Value::Array(pages)) = item_mut(lists, at)
                .as_dictionary_mut()
                .unwrap()
                .get_mut("iconLists")
        {
            pages.insert(0, Value::Array(Vec::new()));
        }
    }
    if let Some((k, on)) = t.icon_type {
        let targets = if on == 0 {
            spots(lists, is_raw_folder)
        } else {
            spots(lists, is_plain_app)
        };
        if let Some(at) = pick(&targets, k) {
            item_mut(lists, at)
                .as_dictionary_mut()
                .unwrap()
                .insert("iconType".into(), "future".into());
        }
    }
    if let Some(how) = t.unique {
        let single = |v: &Value| {
            v.as_dictionary().is_some_and(|d| {
                str_of(d, "elementType") == Some("widget") && !d.contains_key("elements")
            })
        };
        if let Some(&at) = spots(lists, single).first() {
            let d = item_mut(lists, at).as_dictionary_mut().unwrap();
            let bad = match how {
                0 => Value::Boolean(false),
                1 => Value::String(String::new()),
                _ => Value::Integer(5.into()),
            };
            d.insert("uniqueIdentifier".into(), bad);
            d.insert("userSelectedElementIdentifier".into(), "old-config".into());
        }
    }
}

/// `id_less_widget` and `crowd`: widgets the phone renames, pages it reflows or spills.
fn twist_round3(dev: &mut SimDevice, lists: &mut [Value], t: Twist) {
    let page_of = |k: u16, lists: &[Value]| 1 + usize::from(k) % (lists.len() - 1).max(1);
    let widget = |id: Option<&str>| {
        let mut d = Dictionary::new();
        if let Some(id) = id {
            d.insert("displayIdentifier".into(), id.into());
        }
        d.insert("elementType".into(), "widget".into());
        d.insert("iconType".into(), "custom".into());
        d.insert("bundleIdentifier".into(), "app.tidy.r3.widgets".into());
        d.insert("gridSize".into(), "small".into());
        Value::Dictionary(d)
    };
    if let Some(k) = t.id_less_widget {
        let page = page_of(k, lists);
        if let Some(items) = lists.get_mut(page).and_then(Value::as_array_mut) {
            items.push(widget(None));
            items.push(widget(Some("widget:1")));
        }
    }
    if let Some((k, n, stack)) = t.crowd {
        let page = page_of(k, lists);
        let Some(items) = lists.get_mut(page).and_then(Value::as_array_mut) else {
            return;
        };
        if stack {
            let mut d = Dictionary::new();
            d.insert("iconType".into(), "custom".into());
            d.insert(
                "displayIdentifier".into(),
                "6F1C0000-0000-4000-8000-0000000000C1".into(),
            );
            d.insert("gridSize".into(), "medium".into());
            let mut e = Dictionary::new();
            e.insert("uniqueIdentifier".into(), "SIM-R3-ELEM".into());
            d.insert("elements".into(), Value::Array(vec![Value::Dictionary(e)]));
            items.push(Value::Dictionary(d));
        }
        for i in 0..n {
            let id = format!("app.tidy.crowd.{i}");
            dev.state_mut().install(tidy_sim::App::user(&id, "Crowd"));
            let mut d = Dictionary::new();
            d.insert("bundleIdentifier".into(), id.clone().into());
            d.insert("displayIdentifier".into(), id.into());
            items.push(Value::Dictionary(d));
        }
    }
}

/// `drift`, `app_type` and `unreported_clip`: the phone changes after the read, or holds what
/// a read does not show.
fn twist_phone(dev: &mut SimDevice, lists: &[Value], t: Twist) {
    if t.unreported_clip || t.fill {
        let mut d = Dictionary::new();
        d.insert(
            "displayIdentifier".into(),
            "5EC10000-0000-4000-8000-0000000000C9".into(),
        );
        d.insert("displayName".into(), "Unreported".into());
        d.insert(
            "webClipURL".into(),
            "https://unreported.tidy.invalid/".into(),
        );
        dev.state_mut().unreported_web.push(d);
    }
    if let Some((k, how)) = t.drift {
        if how == 0 {
            if let Some(id) = pick(&plain_app_ids(lists), k) {
                dev.state_mut().uninstall(&id);
            }
        } else {
            dev.state_mut()
                .install(tidy_sim::App::user("app.tidy.drift.new", "Drift New"));
        }
    }
    if let Some(k) = t.app_type {
        let ids: Vec<String> = dev.state().apps.keys().cloned().collect();
        if let Some(id) = pick(&ids, k) {
            dev.state_mut().apps.get_mut(&id).unwrap().kind =
                tidy_sim::AppKind::Other("Usr".to_owned());
        }
    }
}

/// Apps a phone for `Twist::fill` holds in the library: enough to fill every page edits make.
const FILL_SPARE: usize = 24 * 16;

/// A seeded sim phone for `Twist::fill`: no widget-like item (K8 refuses a full page with one,
/// and a lone widget's page has room), and [`FILL_SPARE`] apps in the library only.
fn full_phone(quirks: &Quirks, seed: u64, pages: usize, folders: usize) -> SimDevice {
    let mut state = synth(seed, pages, folders, 0);
    for i in 0..FILL_SPARE {
        state.install(tidy_sim::App::user(
            &format!("app.tidy.fill.{i:03}"),
            "Fill",
        ));
    }
    SimDevice::new(state, quirks.clone())
}

/// `Twist::fill`, after the edits: each page that is not locked takes spare apps at its end
/// until no cell is free under the session's grid. A page the session's grid holds whole may
/// still have room on the phone (`Twist::tight`).
fn fill_pages(session: &mut Session, inv: &tidy_core::Inventory) {
    let cells = usize::from(session.layout().grid().cells());
    let mut spare = (0..FILL_SPARE).map(|i| format!("app.tidy.fill.{i:03}"));
    for p in 0..session.layout().pages().len() {
        loop {
            let page = &session.layout().pages()[p];
            let used: usize = page
                .tiles()
                .iter()
                .map(|t| usize::from(t.cells().unwrap_or(0)))
                .sum();
            if page.lock().is_some() || used >= cells {
                break;
            }
            let to = Place {
                container: Container::Page(page.key()),
                index: page.tiles().len(),
            };
            let Some(icon) = spare.next().and_then(|id| inv.library_icon(&id)) else {
                return;
            };
            if session.from_library(icon, to).is_err() {
                break;
            }
        }
    }
}

/// `layout` with page `k` or the first opaque item left out, through the checked constructor.
fn dropped(layout: &Layout, t: Twist) -> Layout {
    let mut pages = layout.pages().to_vec();
    if let Some(k) = t.drop_page
        && !pages.is_empty()
    {
        pages.remove(usize::from(k) % pages.len());
    }
    if t.drop_opaque
        && let Some(i) = pages.iter().position(|p| {
            p.lock().is_none() && p.tiles().iter().any(|x| matches!(x, Tile::Opaque(_)))
        })
    {
        let p = &pages[i];
        let tiles: Vec<Tile> = p
            .tiles()
            .iter()
            .filter(|x| !matches!(x, Tile::Opaque(_)))
            .cloned()
            .collect();
        pages[i] = std::sync::Arc::new(tidy_core::Page::new(p.key(), tiles, p.pins().clone()));
    }
    Layout::new(
        layout.grid().clone(),
        std::sync::Arc::new(layout.dock().to_vec()),
        pages,
    )
    .unwrap_or_else(|_| layout.clone())
}

/// Item ids of a raw list in order: a bare string, a dictionary's display or bundle id, a
/// folder's children in brackets.
fn raw_ids(items: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for v in items {
        match v {
            Value::String(s) => out.push(s.clone()),
            Value::Dictionary(d) if str_of(d, "listType") == Some("folder") => {
                out.push("[".to_owned());
                for p in d
                    .get("iconLists")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    out.extend(raw_ids(p.as_array().map_or(&[][..], Vec::as_slice)));
                }
                out.push("]".to_owned());
            }
            Value::Dictionary(_) => out.push(id_of(v)),
            _ => out.push("?".to_owned()),
        }
    }
    out
}

/// The non-empty page lists of a list-form reply.
fn raw_pages(r: &tidy_core::RawReply) -> Vec<Vec<Value>> {
    r.value().as_array().unwrap()[1..]
        .iter()
        .filter_map(Value::as_array)
        .filter(|p| !p.is_empty())
        .cloned()
        .collect()
}

/// The inventory of the sim, or `None` when core refuses it (an unknown `ApplicationType`).
fn try_inventory(dev: &SimDevice) -> Option<tidy_core::Inventory> {
    let bytes = dev.lookup(&tidy_sim::LookupOptions::for_write());
    let raw = tidy_core::RawMessage::parse(bytes::Bytes::from(bytes)).ok()?;
    let raw = tidy_core::RawInventory::new(raw.clone(), &raw).ok()?;
    tidy_core::decode_inventory(&raw, &tidy_core::HelperList::default()).ok()
}

/// How one case ended on one profile.
#[derive(Clone, Copy, PartialEq)]
enum Ended {
    /// `validate` or `build_payload` refused.
    Refused,
    /// The self-check passed and the sim's next read is the target, modulo the one exclusion
    /// (P25) when `Shapes::clip`.
    Landed(Shapes),
}

/// What a landed write held, so the property can show each branch of its oracle ran.
#[derive(Clone, Copy, PartialEq, Default)]
#[allow(clippy::struct_excessive_bools)] // independent facts, counted one by one
struct Shapes {
    /// The target has a locked page (sent as read).
    locked: bool,
    /// A page of the phone had a gap before the write.
    gaps: bool,
    /// A page of the phone had a pin before the write.
    phone_pins: bool,
    /// The draft has a pin.
    draft_pins: bool,
    /// The phone put the unreported clip on a page (P25): the clip left a copy of the reply and
    /// of the sim's pages, and the oracle checked the rest of the same reply.
    clip: bool,
    /// The phone held the unreported clip on a profile that places it, and no page had room
    /// for it: it stayed unreported, and the oracle checked the whole reply.
    no_room: bool,
}

/// One case on one profile: tidy refuses, or the self-check passed and the sim's next read is
/// the target.
fn refuse_or_land(
    quirks: &Quirks,
    case: &Case,
    t: Twist,
    format: PlistFormat,
) -> Result<Ended, TestCaseError> {
    let (_, seed, pages, folders, widgets, steps) = case;
    let mut dev = if t.fill {
        full_phone(quirks, *seed, *pages, *folders)
    } else {
        phone(quirks, *seed, *pages, *folders, *widgets)
    };
    let src = twisted(&mut dev, t);
    let Some(inv) = try_inventory(&dev) else {
        return Ok(Ended::Refused);
    };
    let mut session = Session::read(
        &src.reply,
        std::sync::Arc::new(decode_grid(t)),
        &tidy_core::Looks::new(),
    )
    .unwrap()
    .0;
    // Edits are not undone when validation refuses them: any layout an edit makes is a target.
    edit(&mut session, None, &inv, ALL, steps);
    if t.fill {
        fill_pages(&mut session, &inv);
    }
    let target = dropped(session.layout(), t);
    let flags = WireFlags {
        plist_format: format,
        ..WireFlags::default()
    };
    let Ok(built) = payload(&src, &inv, &target, flags) else {
        return Ok(Ended::Refused);
    };
    let held = dev
        .state()
        .unreported_web
        .iter()
        .find(|d| str_of(d, "displayIdentifier") == Some(UNREPORTED_CLIP))
        .cloned();
    let before = dev.state().pages.clone();
    let hidden = dev.state().unreported_web.clone();
    let cols = dev.state().grid.cols();
    let shapes = Shapes {
        locked: target.pages().iter().any(|p| p.lock().is_some()),
        gaps: before.iter().any(|p| p.has_gap(cols)),
        phone_pins: before.iter().any(|p| !p.pins.is_empty()),
        draft_pins: target.pages().iter().any(|p| !p.pins().is_empty()),
        ..Shapes::default()
    };
    let mut notes = send(&mut dev, &built);
    let is_clip =
        |n: &SetNote| matches!(n, SetNote::StrayWebClipPlaced(id) if id == UNREPORTED_CLIP);
    let clip = notes.iter().any(is_clip);
    let on_page = dev
        .state()
        .pages
        .iter()
        .any(|p| p.slots.iter().any(|s| s.icon.id == UNREPORTED_CLIP));
    prop_assert!(
        on_page == clip,
        "P25: the clip is on a page: {on_page}, the sim says it placed it: {clip}"
    );
    hidden_after_write(&hidden, &dev.state().unreported_web, clip).map_err(TestCaseError::fail)?;
    // The one reply every check below judges, and the sim's pages it shows. An exclusion is a
    // transform of these copies; nothing is read again.
    let back = read(&mut dev);
    let mut reply = back.reply.value().clone();
    let mut sim = dev.state().pages.clone();
    let mut no_room = false;
    let profile = profile_name(dev.quirks());
    if clip {
        // The one exclusion, P25 (`tidy-sim` `apply.rs`, `stray_web_clips`): after the write the
        // phone put a web clip on a page that neither the source read nor the inventory shows,
        // a lone widget's page included. No check before the write can see it. Only a profile
        // known to do so may: on any other, the clip is a failure, not an exclusion.
        prop_assert!(
            places_stray_clips(profile),
            "P25: profile {profile} put the hidden clip on a page"
        );
        let verdict = readback(&back, &target, &src, &built, &inv);
        take_out_the_clip(&mut reply, &mut sim, dev.state(), held.as_ref(), &verdict)
            .map_err(TestCaseError::fail)?;
        notes.retain(|n| !is_clip(n));
    } else if held.is_some() && places_stray_clips(profile) {
        // The profile places the clip wherever its rule finds room, so none was left.
        let room = first_free_after_last(&sim, dev.state().grid);
        prop_assert!(
            room.is_none(),
            "P25: the clip stayed off while {room:?} had room"
        );
        no_room = true;
    }
    let bad: Vec<_> = notes.iter().filter(|n| is_failure(n)).collect();
    prop_assert!(
        bad.is_empty(),
        "the sim punished the payload: {:?}\n{:?}",
        bad,
        t
    );
    let locked = |i: usize, page: &tidy_core::Page| as_read(&src, i, page);
    let same =
        expect(&target, dev.quirks(), &before, &locked).and_then(|want| check(&want, &reply, &sim));
    prop_assert!(same.is_ok(), "{}\n{:?}", same.unwrap_err(), t);
    Ok(Ended::Landed(Shapes {
        clip,
        no_room,
        ..shapes
    }))
}

/// Whether the phone of `profile` puts a web clip it does not report on a page after a write
/// (P25). The one rule for the exclusion and for the no-room check of [`refuse_or_land`]: by the
/// profile's name, never by the sim's quirk flag, so the oracle stays independent of the sim. A
/// name not listed panics.
fn places_stray_clips(profile: &str) -> bool {
    match profile {
        "ios27_0" | "ios27_2" => true,
        "ideal" | "ios26_6" => false,
        other => panic!("places_stray_clips: no rule for profile {other:?}; add one"),
    }
}

/// A locked page went out as read: locked page `i` of the target, `page`, is the source's page,
/// entry by entry, with no change at all ([`Side::Read`]).
fn as_read(src: &sim_kit::Read, i: usize, page: &tidy_core::Page) -> Result<(), String> {
    let j = src
        .layout()
        .pages()
        .iter()
        .position(|p| p.key() == page.key())
        .ok_or_else(|| format!("locked page {i} is not in the source"))?;
    let src_pages = raw_pages(&src.reply);
    let read = src_pages
        .get(j)
        .ok_or_else(|| format!("locked page {i}: the source has no page {j}"))?;
    let entries: Vec<Entry> = page.tiles().iter().map(|t| entry(t, Side::Read)).collect();
    check_list(
        &format!("locked page {i}, as the source read it"),
        &entries,
        read,
    )
}

/// The P25 exclusion, on copies of the one reply (`reply`) and of the sim's pages after the
/// write (`pages`), before the oracle checks them. The readback must not take the result for
/// the target: the comparator either says it is not the target, or matches it only by naming
/// the clip as added (G8). The exclusion is the clip alone. On the sim: one slot holds the clip
/// as the phone held it (`held`), the store holds the same, and the slot is on the cell the
/// sim's rule gives it. In the reply: one entry carries the clip's id, at that slot's place (a
/// read shows a page's slots in cell order, the dock first), and it is `held` by
/// representation. Exactly that slot and that entry leave the copies; the oracle checks the
/// rest of the same reply.
fn take_out_the_clip(
    reply: &mut Value,
    pages: &mut [tidy_sim::Page],
    state: &tidy_sim::SbState,
    held: Option<&Dictionary>,
    verdict: &Verdict,
) -> Result<(), String> {
    let held = held.ok_or("the sim placed a clip the phone did not hold")?;
    let named = |t: &Tolerance| matches!(t, Tolerance::WebClipsAdded(ids) if ids.iter().any(|d| d.as_str() == UNREPORTED_CLIP));
    let reported = match verdict {
        Verdict::Match { tolerated, .. } => tolerated.iter().any(named),
        _ => true,
    };
    if !reported {
        return Err(format!(
            "P25: a stray web clip read back as the target: {verdict:?}"
        ));
    }
    let (page, at) = the_clip_as_held(pages, state, held)?;
    let cell = pages[page].slots.remove(at).cell;
    let want = first_free_after_last(pages, state.grid);
    if want != Some((page, cell)) {
        return Err(format!(
            "P25: the clip is on page {page} cell {cell}, the first page with room is {want:?}"
        ));
    }
    let lists = reply
        .as_array_mut()
        .ok_or("the reply is not the list form")?;
    let found: Vec<(usize, usize)> = lists
        .iter()
        .enumerate()
        .flat_map(|(l, list)| {
            list.as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .filter(|(_, v)| {
                    v.as_dictionary()
                        .is_some_and(|d| str_of(d, "displayIdentifier") == Some(UNREPORTED_CLIP))
                })
                .map(move |(k, _)| (l, k))
        })
        .collect();
    if found != [(page + 1, at)] {
        return Err(format!(
            "P25: the reply holds the clip at {found:?} (list, entry), the sim on page {page} \
             slot {at}"
        ));
    }
    let entry = lists[page + 1].as_array_mut().expect("a list").remove(at);
    let same = entry
        .as_dictionary()
        .is_some_and(|d| dict_repr(d, Keys::InOrder) == dict_repr(held, Keys::InOrder));
    if !same {
        return Err(format!(
            "P25: the reply's clip is {entry:?}, the phone held {held:?}"
        ));
    }
    Ok(())
}

/// The one slot of `pages` that holds the unreported clip: a web clip whose dictionary is, key
/// by key and byte by byte, `held`, the clip the sim's store held before the write; and the
/// store holds the same. Returns its page and slot index.
fn the_clip_as_held(
    pages: &[tidy_sim::Page],
    state: &tidy_sim::SbState,
    held: &Dictionary,
) -> Result<(usize, usize), String> {
    let found: Vec<(usize, usize)> = pages
        .iter()
        .enumerate()
        .flat_map(|(i, p)| {
            p.slots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.icon.id == UNREPORTED_CLIP)
                .map(move |(k, _)| (i, k))
        })
        .collect();
    let [(page, at)] = found.as_slice() else {
        return Err(format!("the clip's id is on {} cells", found.len()));
    };
    let slot = &pages[*page].slots[*at];
    if !matches!(slot.icon.kind, tidy_sim::IconKind::WebClip) {
        return Err(format!("the placed item is a {:?}", slot.icon.kind));
    }
    let same = |d: &Dictionary| {
        tidy_core::RawDict::new(d.clone()).same_repr(&tidy_core::RawDict::new(held.clone()))
    };
    if !same(&slot.icon.raw) {
        return Err(format!(
            "the placed clip is {:?}, the phone held {held:?}",
            slot.icon.raw
        ));
    }
    match state.web_items.get(UNREPORTED_CLIP) {
        Some(d) if same(d) => Ok((*page, *at)),
        other => Err(format!("the store holds {other:?} for the clip")),
    }
}

/// Where the sim puts a 1x1 clip on `pages` (P25), derived here from its rule, not by calling
/// it: the first page, in order, with a free cell at or after the cell of its last icon, and
/// that cell. `stray_web_clips` appends the clip to a page with every icon held on its cell,
/// and an appended icon flows after the last held cell (`tidy-sim` `place.rs`). `None` if no
/// page has room.
fn first_free_after_last(pages: &[tidy_sim::Page], grid: tidy_sim::Grid) -> Option<(usize, u8)> {
    let (cols, rows) = (usize::from(grid.cols()), usize::from(grid.rows()));
    pages.iter().enumerate().find_map(|(i, p)| {
        let mut used = vec![false; cols * rows];
        for s in &p.slots {
            let f = s.icon.footprint();
            let (col, row) = (usize::from(s.cell) % cols, usize::from(s.cell) / cols);
            for y in row..row + usize::from(f.h) {
                for x in col..col + usize::from(f.w) {
                    used[y * cols + x] = true;
                }
            }
        }
        let last = p
            .slots
            .iter()
            .map(|s| usize::from(s.cell))
            .max()
            .unwrap_or(0);
        (last..cols * rows)
            .find(|&c| !used[c])
            .map(|c| (i, u8::try_from(c).expect("a grid has at most 256 cells")))
    })
}

/// The web clips the phone holds unreported after a write (P25), against `before`: the held
/// clip is gone exactly once when the sim placed it; it stays, intact, when it did not (no
/// room, or a profile that never places it). Every other entry is unchanged, in order.
fn hidden_after_write(
    before: &[Dictionary],
    after: &[Dictionary],
    placed: bool,
) -> Result<(), String> {
    let mut want: Vec<&Dictionary> = before.iter().collect();
    if placed {
        let at = want
            .iter()
            .position(|d| str_of(d, "displayIdentifier") == Some(UNREPORTED_CLIP))
            .ok_or("P25: the sim placed a clip the phone did not hold")?;
        want.remove(at);
    }
    let repr_of = |d: &Dictionary| dict_repr(d, Keys::InOrder);
    let want: Vec<V> = want.into_iter().map(repr_of).collect();
    let got: Vec<V> = after.iter().map(repr_of).collect();
    if want == got {
        Ok(())
    } else {
        Err(format!(
            "P25: the phone holds unreported {got:?}, want {want:?} (placed: {placed})"
        ))
    }
}

const UNREPORTED_CLIP: &str = "5EC10000-0000-4000-8000-0000000000C9";

/// The comparator's verdict on `back` after `built` went out for `target` from `src`.
///
/// The comparator is crate-private: a session judges, its draft the target. The target here is
/// made through `Layout::new` ([`dropped`]), which no session edit reaches, so the session reads
/// the payload's own tree instead: its dock and pages in the list form a read returns. The
/// self-check proved that tree decodes to `target`; here every tile must project the same
/// ([`Entry`], by representation), and every pin of the target is put on the session's draft.
fn readback(
    back: &sim_kit::Read,
    target: &Layout,
    src: &sim_kit::Read,
    built: &tidy_core::WirePayload,
    inv: &tidy_core::Inventory,
) -> Verdict {
    let bundle = |s: &str| tidy_core::BundleId::parse(s).unwrap();
    let facts = WriteFacts::new(
        built.ignored().iter().map(|d| bundle(d.as_str())),
        inv.home_eligible(true).map(|a| a.bundle.clone()),
    );
    let state = built.state().as_dictionary().expect("the dictionary form");
    let mut top = vec![state["buttonBar"].clone()];
    top.extend(
        state["iconLists"]
            .as_array()
            .expect("pages")
            .iter()
            .cloned(),
    );
    let mut bytes = Vec::new();
    Value::Array(top).to_writer_binary(&mut bytes).unwrap();
    let expect = tidy_core::RawReply::parse(bytes::Bytes::from(bytes)).unwrap();
    // The draft's own grid: the session decoded with it (`Twist::tight`), and so does the judge.
    let mut j = judge::Judge::with_grid(&expect, target.grid().clone());
    // The tree is the payload's dock and pages only: a read never shows pins (P18), so the
    // draft takes the target's pins by edit, and then holds every pin the target holds.
    for page in target.pages() {
        for (id, cell) in page.pins().iter() {
            j.session.pin(id, *cell).expect("the target's pin is valid");
        }
    }
    for (i, (got, want)) in j
        .session
        .layout()
        .pages()
        .iter()
        .zip(target.pages())
        .enumerate()
    {
        assert_eq!(got.pins(), want.pins(), "page {i}: the judge's draft pins");
    }
    // The payload's tree is the target, by wire id: an item whose id repeated in the source read
    // decodes as `Anon` in the target and by its display id here, once one copy is left (core
    // §2.5), so model ids and `canon` differ while the content does not. A single widget's
    // `uniqueIdentifier` is the one key the encoder adds (P12): both sides carry it ([`Side::Sent`]).
    let (got, want) = (j.session.layout(), target);
    let sent = Side::Sent { cut: true };
    let dock_of =
        |l: &Layout| -> Vec<Entry> { l.dock().iter().map(|t| dock_entry(t, sent)).collect() };
    assert_eq!(dock_of(got), dock_of(want), "the payload's dock");
    assert_eq!(got.pages().len(), want.pages().len(), "the payload's pages");
    for (i, (x, y)) in got.pages().iter().zip(want.pages()).enumerate() {
        // A page with pins goes out in cell order (P19); the target holds it in model order.
        // A locked target page went out as read, so no date of it is cut on either side.
        let encoded = Side::Sent {
            cut: y.lock().is_none(),
        };
        assert_eq!(
            page_entries(got.grid(), x, encoded),
            page_entries(want.grid(), y, encoded),
            "page {i} of the payload's tree"
        );
    }
    j.judge(&back.reply, &src.reply, &facts, &ReadbackPolicy::strict())
}

/// The governing property: for any source read, any change of the phone between the read and
/// the lookup, and any edits, `validate` and `build_payload` either refuse, or the self-check
/// passed and the sim, on every profile, ends in the target. Sources carry locked pages, legacy
/// folders, dated and deep opaque items, repeated ids, items without an id, folders with an
/// empty page, unknown `iconType` values, malformed `uniqueIdentifier` values; the phone drops
/// or adds an app or reports an unknown `ApplicationType`; targets include layouts `validate`
/// refuses.
///
/// "The target" includes the sim's own cell of every item, not only the order a read shows
/// (P18). On a page the documented limit covers (an unchanged page sent without pins on a
/// profile that keeps gaps, pinned or not; rounds 5 and 7, finding 1), the page must hold
/// exactly the old page's cells (see [`kept_cells`]).
///
/// Every landed run reads the phone once after the write, and the one oracle ([`check`]) judges
/// that reply whole. The one exclusion is P25: the web clip the phone held unreported and put on
/// a page after the write. The comparator must name the clip or not match; the phone holds it
/// unreported no more, exactly once (see [`hidden_after_write`]); then exactly the clip's entry
/// leaves a copy of that same reply, and its slot a copy of the sim's pages
/// ([`take_out_the_clip`]), and the oracle checks the rest. With no room for the clip, it stays
/// unreported and the oracle checks the whole reply.
///
/// Runs `PROPTEST_CASES` cases (64 by default) from `PROPTEST_RNG_SEED` when set. Prints how
/// many profile runs landed a write, and fails if none did: a property that only refuses
/// proves nothing. From 256 cases it also fails if no run landed with the unreported clip
/// placed, with it held and no room, with a gap or a pin on the phone, or with a pin in the
/// draft; from 1024, with a locked page.
///
/// A locked page lands only when the write's grid is larger than the one the session decoded
/// with (`Twist::tight`): every other reason decode locks a page is one the self-check refuses
/// under any grid. An item with no known footprint fails K8; an entry that is not a dictionary
/// fails K1; a folder with no pages, an empty folder page, or a folder or widget-like item in a
/// folder fails K5; a page or a folder page over the grid fails K8 or K5 under the same grid.
#[test]
fn refuse_or_land_on_every_profile() {
    use proptest::test_runner::{TestRunner, contextualize_config};
    use std::cell::Cell;

    let config = contextualize_config(ProptestConfig {
        source_file: Some(file!()),
        ..ProptestConfig::with_cases(64)
    });
    let (runs, landed) = (Cell::new(0u32), Cell::new(0u32));
    let seen = Cell::new([0u32; 6]);
    let count = |sh: Shapes| {
        landed.set(landed.get() + 1);
        let mut n = seen.get();
        let facts = [
            sh.locked,
            sh.gaps,
            sh.phone_pins,
            sh.draft_pins,
            sh.clip,
            sh.no_room,
        ];
        for (i, on) in facts.into_iter().enumerate() {
            n[i] += u32::from(on);
        }
        seen.set(n);
    };
    let mut runner = TestRunner::new(config.clone());
    let result = runner.run(
        &(arb_case(), arb_twist(), any::<bool>()),
        |(case, t, binary)| {
            let format = if binary {
                PlistFormat::Binary
            } else {
                PlistFormat::Xml
            };
            for (_, quirks) in Quirks::profiles() {
                runs.set(runs.get() + 1);
                if let Ended::Landed(sh) = refuse_or_land(&quirks, &case, t, format)? {
                    count(sh);
                }
            }
            Ok(())
        },
    );
    if let Err(e) = result {
        panic!("{e}");
    }
    let [locked, gaps, phone_pins, draft_pins, clip, no_room] = seen.get();
    eprintln!(
        "refuse_or_land_on_every_profile: {} cases, {} profile runs, {} landed a write",
        config.cases,
        runs.get(),
        landed.get(),
    );
    eprintln!(
        "  of those: {clip} with the unreported clip placed, {no_room} with it held and no room, \
         {locked} with a locked page, {gaps} with a gap on the phone, {phone_pins} with a pin on \
         the phone, {draft_pins} with a pin in the draft"
    );
    assert!(landed.get() > 0, "no case landed a write");
    // Each branch of the oracle must have run, or its checks prove nothing. In 256 cases on
    // ten seeds (1 to 8, 11, 13), 14 to 32 runs land with the clip placed and 8 to 24 with it
    // held and no room (`Twist::fill`), so the check needs 256 cases or more.
    if config.cases >= 256 {
        for (n, what) in [
            (clip, "the unreported clip placed"),
            (no_room, "the unreported clip held and no room"),
            (gaps, "a gap on the phone"),
            (phone_pins, "a pin on the phone"),
            (draft_pins, "a pin in the draft"),
        ] {
            assert!(n > 0, "no case landed with {what}");
        }
    }
    // A locked page lands only under `Twist::tight`: 3 to 35 runs in 256 cases on eight seeds.
    if config.cases >= 1024 {
        assert!(locked > 0, "no case landed with a locked page");
    }
}

/// Round 6, finding 1: on `ideal` a page the phone held with a gap keeps its cells only while
/// the write sends it unchanged. The phone holds `[x.a@0, x.b@8]` (`x.b` pinned); the draft
/// moves `x.b` to the dock and puts `x.c` after `x.a`. The edited page is new to the sim, so it
/// packs it: `[x.a@0, x.c@1]` on every profile, and the oracle checks every cell.
#[test]
fn r6_f1_an_edited_page_is_checked_cell_by_cell() {
    use tidy_core::DisplayId;
    use tidy_sim::{App, Icon as SimIcon, SbState};
    for (name, quirks) in Quirks::profiles() {
        let mut state = SbState::empty();
        for id in ["x.a", "x.b", "x.c"] {
            state.install(App::user(id, "Fake"));
        }
        let page = tidy_sim::fixture::gapped_page(
            &mut state,
            vec![SimIcon::app("x.a"), SimIcon::app("x.b")],
            &[0, 8],
        );
        state.pages = vec![page];
        let mut dev = SimDevice::new(state, quirks);
        let src = read(&mut dev);
        let inv = inventory(&dev);
        let mut session = Session::read(
            &src.reply,
            std::sync::Arc::new(tidy_core::Grid::default()),
            &tidy_core::Looks::new(),
        )
        .unwrap()
        .0;
        let b = ItemId::Display(DisplayId::parse("x.b").unwrap());
        let page = Container::Page(session.layout().pages()[0].key());
        session
            .move_item(
                &b,
                Place {
                    container: Container::Dock,
                    index: 0,
                },
            )
            .unwrap();
        session
            .from_library(
                inv.library_icon("x.c").unwrap(),
                Place {
                    container: page,
                    index: 1,
                },
            )
            .unwrap();
        let target = session.layout().clone();
        let built = payload(&src, &inv, &target, WireFlags::default()).unwrap();
        let before = dev.state().pages.clone();
        let notes = send(&mut dev, &built);
        assert!(!notes.iter().any(is_failure), "{name}: {notes:?}");
        let cells: Vec<(&str, u8)> = dev.state().pages[0]
            .slots
            .iter()
            .map(|s| (s.icon.id.as_str(), s.cell))
            .collect();
        assert_eq!(cells, [("x.a", 0), ("x.c", 1)], "{name}");
        let back = read(&mut dev);
        same_layout(&target, &dev, &before, back.reply.value())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

/// Round 7, finding 1: the documented limit holds with no pin at all. The phone holds
/// `[x.a@0, x.b@8]` with an empty pin map; the draft is the read, unchanged and unpinned. The
/// page goes out without pins and its icons and order equal the old page, so `ideal` (gaps
/// kept) keeps the old cells `[0, 8]` and the three iOS profiles compact it to `[0, 1]`. The
/// oracle's [`kept_cells`] covers the page on `ideal` and checks the old cells exactly.
/// Each profile rule of the oracle names every profile the sim runs, and refuses a name it
/// does not know instead of taking it for one of them.
#[test]
fn profile_rules_cover_every_profile_and_refuse_unknown_names() {
    for (name, _) in Quirks::profiles() {
        keeps_gaps(name);
        places_stray_clips(name);
    }
    for rule in [keeps_gaps, places_stray_clips] {
        let caught = std::panic::catch_unwind(|| rule("ios99_0"));
        assert!(caught.is_err(), "an unknown profile name passed");
    }
}

#[test]
fn r7_f1_an_unchanged_unpinned_page_keeps_its_gap_on_ideal_only() {
    use tidy_sim::{App, Icon as SimIcon, SbState};
    for (name, quirks) in Quirks::profiles() {
        let mut state = SbState::empty();
        for id in ["x.a", "x.b"] {
            state.install(App::user(id, "Fake"));
        }
        let mut page = tidy_sim::fixture::gapped_page(
            &mut state,
            vec![SimIcon::app("x.a"), SimIcon::app("x.b")],
            &[0, 8],
        );
        page.pins.clear();
        state.pages = vec![page];
        let mut dev = SimDevice::new(state, quirks);
        let src = read(&mut dev);
        let inv = inventory(&dev);
        let target = src.layout().clone();
        assert!(target.pages()[0].pins().is_empty(), "{name}");
        let built = payload(&src, &inv, &target, WireFlags::default()).unwrap();
        let before = dev.state().pages.clone();
        let notes = send(&mut dev, &built);
        assert!(!notes.iter().any(is_failure), "{name}: {notes:?}");
        let cells: Vec<(&str, u8)> = dev.state().pages[0]
            .slots
            .iter()
            .map(|s| (s.icon.id.as_str(), s.cell))
            .collect();
        let want: [(&str, u8); 2] = match name {
            "ideal" => [("x.a", 0), ("x.b", 8)],
            "ios26_6" | "ios27_0" | "ios27_2" => [("x.a", 0), ("x.b", 1)],
            other => panic!("no expected cells for profile {other}"),
        };
        assert_eq!(cells, want, "{name}");
        assert_eq!(
            kept_cells(&target.pages()[0], name, &before).is_some(),
            name == "ideal",
            "{name}"
        );
        let back = read(&mut dev);
        same_layout(&target, &dev, &before, back.reply.value())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

/// Round 7, finding 4: the oracle matches cells by kind and id. The phone holds a folder with
/// `x.child` at cell 0 and an app whose id is `folder:x.child` at cell 1; the draft is the
/// read. A string key made both `folder:x.child`, so a sim that swapped their cells (and kept
/// the slot order a read shows) passed. Keyed by kind, the swap fails.
#[test]
fn r7_f4_a_folder_and_an_app_named_like_it_keep_their_own_cells() {
    use tidy_sim::{App, Icon as SimIcon, SbState, Slot};
    const LOOKALIKE: &str = "folder:x.child";
    for (name, quirks) in Quirks::profiles() {
        let mut state = SbState::empty();
        for id in ["x.child", LOOKALIKE] {
            state.install(App::user(id, "Fake"));
        }
        let folder = tidy_sim::fixture::folder("F", vec![vec![SimIcon::app("x.child")]]);
        let page =
            tidy_sim::fixture::packed_page(&mut state, vec![folder, SimIcon::app(LOOKALIKE)]);
        state.pages = vec![page];
        let mut dev = SimDevice::new(state, quirks);
        let src = read(&mut dev);
        let inv = inventory(&dev);
        let target = src.layout().clone();
        let built = payload(&src, &inv, &target, WireFlags::default()).unwrap();
        let before = dev.state().pages.clone();
        let notes = send(&mut dev, &built);
        assert!(!notes.iter().any(is_failure), "{name}: {notes:?}");
        let back = read(&mut dev);
        same_layout(&target, &dev, &before, back.reply.value())
            .unwrap_or_else(|e| panic!("{name}: {e}"));

        // The swap, in the slot order a read shows: the folder first, at cell 1.
        let mut swapped = dev.state().pages[0].clone();
        let cells: Vec<u8> = swapped.slots.iter().map(|s| s.cell).collect();
        assert_eq!(cells, [0, 1], "{name}");
        swapped.slots = swapped
            .slots
            .into_iter()
            .zip([1, 0])
            .map(|(s, cell)| Slot { cell, ..s })
            .collect();
        assert!(
            check_cells(&placed(&target.pages()[0]).unwrap(), &swapped).is_err(),
            "{name}: a folder and an app swapped cells and the oracle passed"
        );
    }
}

// ---- the oracle itself, on hand-built cases ---------------------------------------------------

/// A session on a list-form reply with an empty dock and `pages`.
fn session_of(pages: Vec<Vec<Value>>) -> Session {
    let mut top = vec![Value::Array(Vec::new())];
    top.extend(pages.into_iter().map(Value::Array));
    let mut bytes = Vec::new();
    Value::Array(top).to_writer_binary(&mut bytes).unwrap();
    let reply = tidy_core::RawReply::parse(bytes::Bytes::from(bytes)).unwrap();
    Session::read(
        &reply,
        std::sync::Arc::new(tidy_core::Grid::default()),
        &tidy_core::Looks::new(),
    )
    .unwrap()
    .0
}

/// The read layout of a list-form reply with an empty dock and `pages`.
fn layout_of(pages: Vec<Vec<Value>>) -> Layout {
    session_of(pages).base().clone()
}

/// The entries the first page of `l` must read back as on `side`.
fn first_entries(l: &Layout, side: Side) -> Vec<Entry> {
    page_entries(l.grid(), &l.pages()[0], side).unwrap()
}

/// Whether a reply page holding `got` is the first page of `draft` on `side`.
fn reads_back(draft: &Layout, side: Side, got: &[Value]) -> bool {
    check_list("page 0", &first_entries(draft, side), got).is_ok()
}

/// `v` with its top-level keys in reverse order.
fn reversed(v: &Value) -> Value {
    let d = v.as_dictionary().expect("a dictionary");
    let mut pairs: Vec<(String, Value)> = d.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    pairs.reverse();
    Value::Dictionary(pairs.into_iter().collect())
}

fn dict_of(pairs: Vec<(&str, Value)>) -> Dictionary {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

fn fake_app(id: &str, extra: Vec<(&str, Value)>) -> Value {
    let mut pairs = vec![
        ("bundleIdentifier", Value::from(id)),
        ("displayIdentifier", Value::from(id)),
    ];
    pairs.extend(extra);
    Value::Dictionary(dict_of(pairs))
}

/// A folder holding `x.child`, with the extra top-level keys `extra`, in that order.
fn fake_folder(extra: Vec<(&str, Value)>) -> Value {
    let mut pairs = vec![
        ("listType", Value::from("folder")),
        ("displayName", Value::from("F")),
        (
            "iconLists",
            Value::Array(vec![Value::Array(vec![fake_app("x.child", vec![])])]),
        ),
    ];
    pairs.extend(extra);
    Value::Dictionary(dict_of(pairs))
}

/// A dictionary of string values, keys in the order given.
fn ordered(keys: &[&str]) -> Value {
    Value::Dictionary(dict_of(
        keys.iter().map(|k| (*k, Value::from(*k))).collect(),
    ))
}

/// The tiles of the first page of `l`.
fn first_page(l: &Layout) -> &[Tile] {
    l.pages()[0].tiles()
}

const DRAFT: Side = Side::Back {
    cut: true,
    profile: "ideal",
};

/// PR 12 review, finding 3: nested key order is compared key by key. A folder with
/// `A: {x, y}, B: {y, x}` read back as `B: {x, y}, A: {y, x}` has the same depth-first list
/// of key orders, so the old oracle passed it; each of `A` and `B` changed order. Only the
/// folder's top-level order is the sim's: `B: {y, x}, A: {x, y}` is the draft.
#[test]
fn r8_f3_nested_key_order_is_compared_at_its_own_key() {
    let (xy, yx) = (|| ordered(&["x", "y"]), || ordered(&["y", "x"]));
    let draft = layout_of(vec![vec![fake_folder(vec![("A", xy()), ("B", yx())])]]);
    assert!(matches!(first_page(&draft)[0], Tile::Folder(_)));
    assert!(
        !reads_back(
            &draft,
            DRAFT,
            &[fake_folder(vec![("B", xy()), ("A", yx())])]
        ),
        "A and B swapped their key orders and the oracle passed"
    );
    assert!(
        reads_back(
            &draft,
            DRAFT,
            &[fake_folder(vec![("B", yx()), ("A", xy())])]
        ),
        "the folder's own top-level order is the sim's"
    );
    // A nested dictionary in an app keeps its order too; the app's top level counts.
    let app = |inner: Value| fake_app("x.a", vec![("n", inner)]);
    let draft = layout_of(vec![vec![app(xy())]]);
    assert!(reads_back(&draft, DRAFT, &[app(xy())]));
    assert!(!reads_back(&draft, DRAFT, &[app(yx())]));
    assert!(!reads_back(&draft, DRAFT, &[reversed(&app(xy()))]));
}

/// PR 12 review round 2, finding 3: a pinned page reads back in cell order (P19), and the
/// oracle compares it with the reply in the reply's own order. The old oracle compared a
/// pinned page as a multiset, so a reversed reply passed. `x.a` is pinned at cell 5 beside a
/// folder: in cell order the folder comes first. The folder's top-level order is still the
/// sim's (the documented limit).
#[test]
fn r8_r2_f3_a_pinned_page_reads_back_in_cell_order_only() {
    use tidy_core::DisplayId;
    let folder = || fake_folder(vec![("A", ordered(&["x", "y"]))]);
    let app = || fake_app("x.a", vec![]);
    let mut session = session_of(vec![vec![app(), folder()]]);
    let a = ItemId::Display(DisplayId::parse("x.a").unwrap());
    session.pin(&a, Cell::new(5).unwrap()).unwrap();
    let draft = session.layout();
    assert!(reads_back(draft, DRAFT, &[folder(), app()]));
    assert!(reads_back(draft, DRAFT, &[reversed(&folder()), app()]));
    assert!(
        !reads_back(draft, DRAFT, &[app(), folder()]),
        "a reversed pinned reply passed"
    );
    // Unpinned, the model order is the order sent.
    let draft = layout_of(vec![vec![app(), folder()]]);
    assert!(reads_back(&draft, DRAFT, &[app(), folder()]));
    assert!(!reads_back(&draft, DRAFT, &[folder(), app()]));
}

/// PR 12 review, finding 4: the whole-second cut is the encoder's, on the draft side only, and
/// never on a locked page. An `iconModDate` of `.500` read back as `.000` passed when the
/// projection cut both sides.
#[test]
fn r8_f4_only_the_draft_side_cuts_an_icon_date() {
    let at = |nanos: u32| {
        let t = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, nanos);
        fake_app("x.a", vec![("iconModDate", Value::Date(t.into()))])
    };
    let draft = layout_of(vec![vec![at(500_000_000)]]);
    let locked = Side::Back {
        cut: false,
        profile: "ideal",
    };
    assert!(
        !reads_back(&draft, locked, &[at(0)]),
        "a locked page's .500 read back as .000 and the oracle passed"
    );
    assert!(reads_back(&draft, locked, &[at(500_000_000)]));
    // On a page that is not locked the payload sends the whole second.
    assert!(reads_back(&draft, DRAFT, &[at(0)]));
    assert!(
        !reads_back(&draft, DRAFT, &[at(500_000_000)]),
        "the reply side is never cut"
    );
}

/// PR 12 review, finding 4: reals compare by bit pattern, as `same_repr` does.
#[test]
fn r8_f4_retained_reals_compare_by_representation() {
    let with = |r: f64| fake_app("x.a", vec![("w", Value::Real(r))]);
    let ok =
        |want: f64, got: f64| reads_back(&layout_of(vec![vec![with(want)]]), DRAFT, &[with(got)]);
    assert!(!ok(0.0, -0.0));
    assert!(ok(0.0, 0.0));
    assert!(ok(f64::NAN, f64::NAN));
}

/// The projection's equality is `RawDict::same_repr` on every pair here.
#[test]
fn the_projection_agrees_with_same_repr() {
    let date =
        |s: u64| Value::Date((std::time::UNIX_EPOCH + std::time::Duration::from_secs(s)).into());
    let values = [
        Value::Real(0.0),
        Value::Real(-0.0),
        Value::Real(f64::NAN),
        Value::Integer(0.into()),
        Value::Integer((-1i64).into()),
        Value::Integer(u64::MAX.into()),
        Value::Boolean(false),
        Value::String("0".into()),
        Value::Data(vec![0]),
        date(0),
        date(1),
        Value::Uid(plist::Uid::new(0)),
        Value::Array(vec![]),
        ordered(&["x", "y"]),
        ordered(&["y", "x"]),
    ];
    for a in &values {
        for b in &values {
            let (da, db) = (
                dict_of(vec![("k", a.clone())]),
                dict_of(vec![("k", b.clone())]),
            );
            assert_eq!(
                dict_repr(&da, Keys::InOrder) == dict_repr(&db, Keys::InOrder),
                tidy_core::RawDict::new(da.clone()).same_repr(&tidy_core::RawDict::new(db)),
                "{a:?} and {b:?}"
            );
        }
    }
}

/// PR 12 review, finding 5: the unreported clip is consumed exactly once when the sim placed
/// it, stays intact when it did not, and no other unreported entry changes.
#[test]
fn r8_f5_the_hidden_clip_is_consumed_exactly_once() {
    let clip = dict_of(vec![
        ("displayIdentifier", Value::from(UNREPORTED_CLIP)),
        (
            "webClipURL",
            Value::from("https://unreported.tidy.invalid/"),
        ),
    ]);
    let other = dict_of(vec![
        (
            "displayIdentifier",
            Value::from("5EC10000-0000-4000-8000-0000000000CA"),
        ),
        ("webClipURL", Value::from("https://other.tidy.invalid/")),
    ]);
    let before = vec![other.clone(), clip.clone()];
    assert!(hidden_after_write(&before, std::slice::from_ref(&other), true).is_ok());
    assert!(
        hidden_after_write(&before, &before, true).is_err(),
        "a placed clip left a copy unreported"
    );
    assert!(hidden_after_write(&before, &before, false).is_ok());
    assert!(
        hidden_after_write(&before, std::slice::from_ref(&other), false).is_err(),
        "a clip that found no room is gone"
    );
    let mut changed = clip.clone();
    changed.insert("webClipURL".into(), "https://changed.tidy.invalid/".into());
    assert!(
        hidden_after_write(&before, &[other.clone(), changed], false).is_err(),
        "a clip that found no room changed"
    );
    let mut moved = other.clone();
    moved.insert("displayName".into(), "Other".into());
    assert!(
        hidden_after_write(&before, &[moved], true).is_err(),
        "an unrelated entry changed"
    );
    assert!(
        hidden_after_write(std::slice::from_ref(&other), &[], true).is_err(),
        "the sim placed a clip the phone did not hold"
    );
}

/// PR 12 review, follow-up: a widget's settings keys read back as the REWRITES table says,
/// not as the sim's quirk flag says.
#[test]
fn r8_widget_settings_follow_the_rewrites_table() {
    use rewrites::{SELECTED, UNIQUE};
    let stack = dict_of(vec![
        ("elements", Value::Array(vec![ordered(&["x"])])),
        (UNIQUE, Value::from("x.u")),
        (SELECTED, Value::from("x.e")),
    ]);
    for (name, quirks) in Quirks::profiles() {
        let back = widget_back(&stack, profile_name(&quirks));
        assert_eq!(back.get(UNIQUE), Some(&Value::from("x.u")), "{name}");
        let kept = back.get(SELECTED) == Some(&Value::from("x.e"));
        assert_eq!(kept, matches!(name, "ios26_6" | "ideal"), "{name}");
    }
    let single = dict_of(vec![
        ("elementType", Value::from("widget")),
        (UNIQUE, Value::from("x.u")),
        (SELECTED, Value::from("x.e")),
    ]);
    for (name, _) in Quirks::profiles() {
        let back = widget_back(&single, name);
        assert_eq!(back.get(UNIQUE), None, "{name}");
        assert_eq!(back.get(SELECTED), Some(&Value::from("x.u")), "{name}");
    }
}

/// PR 12 review, findings 3 and 4, through the sim: a folder with `A: {x, y}, B: {y, x}` and
/// an app with a real `-0.0` read back exactly on every profile, on a page without a pin, with
/// `x.a` pinned at cell 0 (cell order is model order) and at cell 5 (the folder comes first).
/// A sim that swapped the nested orders of `A` and `B`, or wrote `-0.0` as `0.0`, fails here;
/// one that only reorders the folder's top-level keys (the documented limit) passes. Round 2,
/// finding 3: the same reply with page 0 reversed fails on every profile.
#[test]
fn r8_nested_orders_and_reals_read_back_exactly() {
    use tidy_core::DisplayId;
    use tidy_sim::{App, Icon as SimIcon, SbState};
    for (name, quirks) in Quirks::profiles() {
        for pin in [None, Some(0), Some(5)] {
            let mut state = SbState::empty();
            for id in ["x.a", "x.child"] {
                state.install(App::user(id, "Fake"));
            }
            let mut app = SimIcon::app("x.a");
            app.raw.insert("w".into(), Value::Real(-0.0));
            let mut folder = tidy_sim::fixture::folder("F", vec![vec![SimIcon::app("x.child")]]);
            folder.raw.insert("A".into(), ordered(&["x", "y"]));
            folder.raw.insert("B".into(), ordered(&["y", "x"]));
            let page = tidy_sim::fixture::packed_page(&mut state, vec![app, folder]);
            state.pages = vec![page];
            let mut dev = SimDevice::new(state, quirks.clone());
            let src = read(&mut dev);
            let inv = inventory(&dev);
            let mut session = Session::read(
                &src.reply,
                std::sync::Arc::new(tidy_core::Grid::default()),
                &tidy_core::Looks::new(),
            )
            .unwrap()
            .0;
            if let Some(cell) = pin {
                let a = ItemId::Display(DisplayId::parse("x.a").unwrap());
                session.pin(&a, Cell::new(cell).unwrap()).unwrap();
            }
            let target = session.layout().clone();
            assert_eq!(target.pages()[0].pins().is_empty(), pin.is_none(), "{name}");
            let built = payload(&src, &inv, &target, WireFlags::default()).unwrap();
            let before = dev.state().pages.clone();
            let notes = send(&mut dev, &built);
            assert!(!notes.iter().any(is_failure), "{name}: {notes:?}");
            let back = read(&mut dev);
            let reply = back.reply.value();
            same_layout(&target, &dev, &before, reply)
                .unwrap_or_else(|e| panic!("{name}, pin {pin:?}: {e}"));
            let mut swapped = reply.clone();
            swapped.as_array_mut().unwrap()[1]
                .as_array_mut()
                .unwrap()
                .reverse();
            assert!(
                same_layout(&target, &dev, &before, &swapped).is_err(),
                "{name}, pin {pin:?}: a reversed reply passed"
            );
        }
    }
}

/// PR 12 review, finding 5, and round 2, findings 1 and 2, through the sim: on a profile that
/// places the unreported clip (P25), a page with room takes it and the phone no longer holds it
/// unreported; with every page full the clip stays unreported, intact. Either way the oracle
/// checks the whole of the one reply, the clip taken out of a copy of it when placed; an
/// unrelated app dictionary changed in that same reply fails it.
#[test]
fn r8_f5_the_sim_consumes_the_clip_once_or_keeps_it() {
    use tidy_sim::{App, Icon as SimIcon, SbState};
    let (name, quirks) = ("ios27_0", Quirks::ios27_0());
    assert!(quirks.stray_webclip_after_write, "{name} places the clip");
    for room in [true, false] {
        let mut state = SbState::empty();
        let n = state.grid.cells() - usize::from(room);
        let ids: Vec<String> = (0..n).map(|i| format!("x.app{i}")).collect();
        for id in &ids {
            state.install(App::user(id, "Fake"));
        }
        let icons = ids.iter().map(|id| SimIcon::app(id)).collect();
        let page = tidy_sim::fixture::packed_page(&mut state, icons);
        state.pages = vec![page];
        state.unreported_web.push(dict_of(vec![
            ("displayIdentifier", Value::from(UNREPORTED_CLIP)),
            (
                "webClipURL",
                Value::from("https://unreported.tidy.invalid/"),
            ),
        ]));
        let mut dev = SimDevice::new(state, quirks.clone());
        let src = read(&mut dev);
        let inv = inventory(&dev);
        let target = src.layout().clone();
        let built = payload(&src, &inv, &target, WireFlags::default()).unwrap();
        let hidden = dev.state().unreported_web.clone();
        let before = dev.state().pages.clone();
        let notes = send(&mut dev, &built);
        let is_clip =
            |n: &SetNote| matches!(n, SetNote::StrayWebClipPlaced(id) if id == UNREPORTED_CLIP);
        let bad: Vec<_> = notes
            .iter()
            .filter(|n| is_failure(n) && !is_clip(n))
            .collect();
        assert!(bad.is_empty(), "{name}: {bad:?}");
        let placed = notes.iter().any(is_clip);
        assert_eq!(placed, room, "{name}, room {room}");
        hidden_after_write(&hidden, &dev.state().unreported_web, placed)
            .unwrap_or_else(|e| panic!("{name}, room {room}: {e}"));
        let back = read(&mut dev);
        let mut reply = back.reply.value().clone();
        let mut sim = dev.state().pages.clone();
        if placed {
            let verdict = readback(&back, &target, &src, &built, &inv);
            take_out_the_clip(
                &mut reply,
                &mut sim,
                dev.state(),
                Some(&hidden[0]),
                &verdict,
            )
            .unwrap_or_else(|e| panic!("{name}, room {room}: {e}"));
        } else {
            assert_eq!(first_free_after_last(&sim, dev.state().grid), None);
        }
        check_unlocked(&target, dev.quirks(), &before, &reply, &sim)
            .unwrap_or_else(|e| panic!("{name}, room {room}: {e}"));
        // The reviewer's attack: an unrelated app dictionary changed in the same reply.
        let mut changed = reply.clone();
        changed.as_array_mut().unwrap()[1].as_array_mut().unwrap()[3]
            .as_dictionary_mut()
            .unwrap()
            .insert("x-tidy-changed".into(), true.into());
        assert!(
            check_unlocked(&target, dev.quirks(), &before, &changed, &sim).is_err(),
            "{name}, room {room}: an app changed and the oracle passed"
        );
    }
}
