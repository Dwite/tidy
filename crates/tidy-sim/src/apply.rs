//! What SpringBoard does with a `setIconState` payload. Parsed with `plist` here, with no help from core.
//!
//! The sim keeps notes of what it did (`SetNote`). A real phone gives no such signal. The notes are for
//! tests that assert why the state changed; a client must never read them.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use plist::stream::{Event, Reader};
use plist::{Date, Dictionary, Value};

use crate::model::{App, Footprint, Grid, Icon, IconKind, Page, SbState, Slot, Widget};
use crate::place::place;
use crate::quirks::{Quirks, ReplyMode, WebReturn};

/// The sim's answer to a send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetResult {
    /// What the phone sends back. A reply proves nothing (P21).
    pub reply: ReplyMode,
    pub outcome: SetOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetOutcome {
    /// The payload was applied. Notes list every deviation from "what the client asked for".
    Applied(Vec<SetNote>),
    /// The payload was ignored whole. State did not change.
    Rejected(Reject),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reject {
    Unparseable(String),
    /// Nesting deeper than `MAX_DEPTH`. Found on the event stream, before a tree exists.
    TooDeep,
    /// More than `MAX_NODES` plist values. Found on the event stream, before a tree exists.
    TooLarge,
    /// A request `{command, iconState}` whose command is not `setIconState` (`None`: no string command).
    NotSetIconState(Option<String>),
    UnknownShape,
    FractionalDate,
    /// No page can hold this icon, not even an empty one, so a spill would never end.
    Unplaceable(String),
}

/// Oracle diagnostics. Each variant names a spec row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetNote {
    /// P1 / W1: apps a list-form write did not mention were put on pages.
    ListFormReadded(Vec<String>),
    /// P2-P4 / W2-W4, W12: apps in neither the pages nor `ignored` were put on pages.
    UnaccountedReadded(Vec<String>),
    /// Apps in neither the pages nor `ignored` went to the App Library (quirk off).
    UnaccountedToLibrary(Vec<String>),
    /// P5 / W5: a folder with `iconType: "folder"` was dropped. `children` icons went with it.
    FolderMarkerDropped {
        name: Option<String>,
        children: usize,
    },
    NestedFolderDropped,
    EmptyFolderDropped,
    /// P11 / W9.
    HelperDropped(String),
    UnknownAppDropped(String),
    UnknownWebItemDropped(String),
    MalformedItemDropped,
    DuplicateDropped(String),
    /// P15 / W6.
    PagesDropped(usize),
    /// W7: icons moved to a new page after the one that overflowed.
    PageOverflowSpilled(usize),
    /// W7 with `overflow_spills` off: icons that did not fit went to the App Library.
    PageOverflowDropped(usize),
    DockOverflow(String),
    EmptyPageDropped,
    /// P10 / W8.
    WebItemReturned {
        id: String,
        how: WebReturn,
    },
    /// A web item in `ignored` left the screen (OQ7, a guess).
    WebItemLeftScreen(String),
    /// P12 / W10.
    WidgetIdReassigned {
        id: String,
    },
    /// P14.
    StackSelectionReset(String),
    /// P18 / W11: the page had a gap and the write carried no pins.
    GapsClosed {
        page: usize,
    },
    BadPinIgnored(String),
    PinsIgnored,
    /// P25.
    WidgetsReflowed {
        page: usize,
    },
    /// P25.
    StrayWebClipPlaced(String),
    /// P20.
    HiddenPagesRevealed(usize),
    /// Both a page and `ignored` named this id. With `ignored_beats_screen` the icon left the screen;
    /// without it the icon stayed.
    OverlapIgnored(String),
}

struct Incoming {
    list_form: bool,
    dock: Vec<Value>,
    pages: Vec<Vec<Value>>,
    ignored: Option<Vec<String>>,
    uuids: Option<Vec<String>>,
    metadata: Option<Dictionary>,
}

/// Deepest nesting the sim reads. A real request nests about ten levels: request, state, pages, page,
/// folder, folder pages, folder page, icon, stack elements, element.
const MAX_DEPTH: usize = 32;
/// Most plist values (keys included) the sim reads. A full 15-page phone is about 10^4.
const MAX_NODES: usize = 500_000;

pub(crate) fn apply(state: &mut SbState, q: &Quirks, payload: &[u8]) -> SetResult {
    let outcome = match plan(state, q, payload) {
        Ok((new, notes)) => {
            *state = new;
            SetOutcome::Applied(notes)
        }
        Err(why) => SetOutcome::Rejected(why),
    };
    SetResult {
        reply: q.reply,
        outcome,
    }
}

/// The state after the write, worked out on a copy. An error leaves the phone as it was.
fn plan(state: &SbState, q: &Quirks, payload: &[u8]) -> Result<(SbState, Vec<SetNote>), Reject> {
    let mut value = parse(payload)?;
    dates_on_tick_grid(&mut value);
    if q.reject_fractional_dates && has_fractional_date(&value) {
        return Err(Reject::FractionalDate);
    }
    let incoming = incoming(unwrap_request(value)?).ok_or(Reject::UnknownShape)?;
    let mut a = Applier {
        old: state,
        new: state.clone(),
        q,
        ignored: incoming.ignored.iter().flatten().cloned().collect(),
        notes: Vec::new(),
        mentioned: BTreeSet::new(),
        seen: BTreeSet::new(),
    };
    a.run(&incoming)?;
    Ok((a.new, a.notes))
}

fn parse(bytes: &[u8]) -> Result<Value, Reject> {
    let bytes = strip_frame(bytes);
    check_limits(bytes)?;
    Value::from_reader(Cursor::new(bytes)).map_err(|e| Reject::Unparseable(e.to_string()))
}

/// One pass over the event stream that builds nothing, so hostile nesting or size is refused before
/// `Value::from_reader` recurses and before any clone or drop walks a tree.
fn check_limits(bytes: &[u8]) -> Result<(), Reject> {
    let mut depth = 0usize;
    for (n, event) in Reader::new(Cursor::new(bytes)).enumerate() {
        if n >= MAX_NODES {
            return Err(Reject::TooLarge);
        }
        match event.map_err(|e| Reject::Unparseable(e.to_string()))? {
            Event::StartArray(_) | Event::StartDictionary(_) => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err(Reject::TooDeep);
                }
            }
            Event::EndCollection => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

/// Move every date down to a whole 100 ns tick. Windows `SystemTime` holds 100 ns ticks and macOS holds
/// nanoseconds, so without this the same payload would store a different date on each platform and the
/// next read would differ. Dates before 1970 stay as they are; icon dates are later.
fn dates_on_tick_grid(v: &mut Value) {
    match v {
        Value::Date(d) => {
            if let Ok(since) = SystemTime::from(*d).duration_since(UNIX_EPOCH) {
                let nanos = since.subsec_nanos();
                *d = Date::from(UNIX_EPOCH + Duration::new(since.as_secs(), nanos - nanos % 100));
            }
        }
        Value::Array(a) => a.iter_mut().for_each(dates_on_tick_grid),
        Value::Dictionary(d) => d.values_mut().for_each(dates_on_tick_grid),
        _ => {}
    }
}

/// A payload may carry the 4-byte big-endian length prefix of the wire frame.
fn strip_frame(b: &[u8]) -> &[u8] {
    match b.split_first_chunk::<4>() {
        Some((head, rest)) if usize::try_from(u32::from_be_bytes(*head)) == Ok(rest.len()) => rest,
        _ => b,
    }
}

fn has_fractional_date(v: &Value) -> bool {
    match v {
        Value::Date(d) => d.to_xml_format().contains('.'),
        Value::Array(a) => a.iter().any(has_fractional_date),
        Value::Dictionary(d) => d.values().any(has_fractional_date),
        _ => false,
    }
}

/// The bare icon state, or the state inside a request `{command: "setIconState", iconState}`. A request
/// with any other command is not a write.
fn unwrap_request(v: Value) -> Result<Value, Reject> {
    let Value::Dictionary(mut d) = v else {
        return Ok(v);
    };
    if !d.contains_key("command") && !d.contains_key("iconState") {
        return Ok(Value::Dictionary(d));
    }
    let command = d
        .get("command")
        .and_then(Value::as_string)
        .map(str::to_owned);
    if command.as_deref() != Some("setIconState") {
        return Err(Reject::NotSetIconState(command));
    }
    d.remove("iconState").ok_or(Reject::UnknownShape)
}

fn incoming(v: Value) -> Option<Incoming> {
    match v {
        Value::Array(a) => {
            let mut it = a.into_iter();
            let dock = items(it.next().unwrap_or(Value::Array(Vec::new())))?;
            let pages = it.map(items).collect::<Option<Vec<_>>>()?;
            Some(Incoming {
                list_form: true,
                dock,
                pages,
                ignored: None,
                uuids: None,
                metadata: None,
            })
        }
        Value::Dictionary(d) => {
            if !d.contains_key("buttonBar") && !d.contains_key("iconLists") {
                return None;
            }
            let dock = match d.get("buttonBar") {
                None => Vec::new(),
                Some(v) => items(v.clone())?,
            };
            let pages = match d.get("iconLists") {
                None => Vec::new(),
                Some(Value::Array(a)) => {
                    a.iter().cloned().map(items).collect::<Option<Vec<_>>>()?
                }
                Some(_) => return None,
            };
            let ignored = d.get("ignored").and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(|v| v.as_string().map(str::to_owned))
                    .collect()
            });
            let uuids = d
                .get("listUniqueIdentifiers")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_string().map(str::to_owned))
                        .collect()
                });
            let metadata = d
                .get("listMetadata")
                .and_then(Value::as_dictionary)
                .cloned();
            Some(Incoming {
                list_form: false,
                dock,
                pages,
                ignored,
                uuids,
                metadata,
            })
        }
        _ => None,
    }
}

fn items(v: Value) -> Option<Vec<Value>> {
    v.into_array()
}

struct Applier<'a> {
    old: &'a SbState,
    new: SbState,
    q: &'a Quirks,
    /// The payload's `ignored` list.
    ignored: BTreeSet<String>,
    notes: Vec<SetNote>,
    /// Ids the payload named on a page or in a folder, even if SpringBoard then dropped the icon.
    mentioned: BTreeSet<String>,
    /// Ids already placed in this write (duplicates are dropped).
    seen: BTreeSet<String>,
}

impl Applier<'_> {
    fn run(&mut self, inc: &Incoming) -> Result<(), Reject> {
        let grid = self.old.grid;
        let mut dock = Vec::new();
        let mut displaced = Vec::new();
        for v in &inc.dock {
            if let Some(icon) = self.parse_icon(v, false) {
                if icon.is_widget() || dock.len() >= usize::from(grid.dock()) {
                    self.notes.push(SetNote::DockOverflow(icon.id.clone()));
                    displaced.push(icon);
                } else {
                    dock.push(icon);
                }
            }
        }

        let mut raw_pages: Vec<(Vec<Icon>, Option<String>)> = Vec::new();
        let uuids = inc.uuids.as_ref().filter(|u| u.len() == inc.pages.len());
        for (i, p) in inc.pages.iter().enumerate() {
            let icons: Vec<Icon> = p.iter().filter_map(|v| self.parse_icon(v, false)).collect();
            raw_pages.push((icons, uuids.map(|u| u[i].clone())));
        }
        if !displaced.is_empty() {
            match raw_pages.first_mut() {
                Some((icons, _)) => icons.extend(displaced),
                None => raw_pages.push((displaced, None)),
            }
        }

        let pin_sets = self.pin_sets(inc, uuids.is_some());
        let mut pages: Vec<Page> = Vec::new();
        for (icons, uuid) in raw_pages {
            let pins = uuid
                .as_ref()
                .and_then(|u| pin_sets.get(u))
                .cloned()
                .unwrap_or_default();
            self.build_page(icons, uuid, pins, &mut pages)?;
        }

        let hidden = self.old.pages.iter().filter(|p| p.hidden).count();
        if hidden > 0 {
            self.notes.push(SetNote::HiddenPagesRevealed(hidden));
        }
        // P15 caps the pages the client sent. `[sim]` assumption: pages SpringBoard adds itself (apps and
        // web items it puts back) are not capped, so what it puts back always shows in a read.
        self.cap_pages(&mut pages);

        let ignored = self.ignored.clone();
        let mut accounted = self.mentioned.clone();
        accounted.extend(ignored.iter().cloned());

        self.put_back_web(&mut pages, &accounted, &ignored)?;
        self.readd_apps(&mut pages, &accounted, inc.list_form)?;
        self.stray_web_clips(&mut pages);

        self.new.dock = dock;
        self.new.pages = pages;
        Ok(())
    }

    /// Per page UUID: id to pinned cell. Empty if the metadata is absent or unusable.
    fn pin_sets(
        &mut self,
        inc: &Incoming,
        uuids_ok: bool,
    ) -> BTreeMap<String, BTreeMap<String, u8>> {
        let mut out = BTreeMap::new();
        let Some(meta) = &inc.metadata else {
            return out;
        };
        if !uuids_ok {
            self.notes.push(SetNote::PinsIgnored);
            return out;
        }
        for (uuid, entry) in meta {
            let Some(entry) = entry.as_dictionary() else {
                continue;
            };
            let cols = entry
                .get("fixedLocationsGridColumns")
                .and_then(Value::as_signed_integer);
            let rows = entry
                .get("fixedLocationsGridRows")
                .and_then(Value::as_signed_integer);
            if cols != Some(i64::from(self.old.grid.cols()))
                || rows != Some(i64::from(self.old.grid.rows()))
            {
                self.notes.push(SetNote::PinsIgnored);
                continue;
            }
            let mut pins = BTreeMap::new();
            if let Some(fixed) = entry.get("fixedLocations").and_then(Value::as_dictionary) {
                for (id, cell) in fixed {
                    if let Some(c) = cell.as_signed_integer().and_then(|c| u8::try_from(c).ok()) {
                        pins.insert(id.clone(), c);
                    }
                }
            }
            out.insert(uuid.clone(), pins);
        }
        out
    }

    // ---- icons -------------------------------------------------------------------------------

    fn parse_icon(&mut self, v: &Value, in_folder: bool) -> Option<Icon> {
        let d = match v {
            Value::String(s) => {
                let mut d = Dictionary::new();
                d.insert("bundleIdentifier".into(), s.clone().into());
                d.insert("displayIdentifier".into(), s.clone().into());
                d
            }
            Value::Dictionary(d) => d.clone(),
            _ => {
                self.notes.push(SetNote::MalformedItemDropped);
                return None;
            }
        };
        let str_of = |k: &str| d.get(k).and_then(Value::as_string).map(str::to_owned);

        let icon_type = str_of("iconType");
        let folder_item = str_of("listType").as_deref() == Some("folder")
            || icon_type.as_deref() == Some("folder");
        if folder_item {
            return self.parse_folder(d, in_folder);
        }
        let widget_like = d.contains_key("elementType")
            || icon_type.as_deref() == Some("custom")
            || d.get("elements").is_some_and(|e| e.as_array().is_some());
        if widget_like {
            return self.parse_widget(d, in_folder);
        }
        let display = str_of("displayIdentifier");
        let bundle = str_of("bundleIdentifier");
        let Some(id) = display.clone().or(bundle.clone()) else {
            self.notes.push(SetNote::MalformedItemDropped);
            return None;
        };
        let known_web = self.old.web_items.contains_key(&id);
        let kind = if d.contains_key("webClipURL") {
            IconKind::WebClip
        } else if known_web || matches!((&display, &bundle), (Some(a), Some(b)) if a != b) {
            IconKind::WebApp
        } else if bundle.is_none() {
            IconKind::Offloaded
        } else {
            IconKind::App
        };
        match kind {
            IconKind::WebClip | IconKind::WebApp => {
                if !known_web {
                    self.notes.push(SetNote::UnknownWebItemDropped(id));
                    return None;
                }
            }
            _ => {
                let Some(app) = self.old.apps.get(&id) else {
                    self.notes.push(SetNote::UnknownAppDropped(id));
                    return None;
                };
                if !app.kind.is_home_eligible() {
                    self.notes.push(SetNote::UnknownAppDropped(id));
                    return None;
                }
                if app.helper && self.q.helpers_dropped {
                    self.mentioned.insert(id.clone());
                    self.notes.push(SetNote::HelperDropped(id));
                    return None;
                }
            }
        }
        if !self.seen.insert(id.clone()) {
            self.notes.push(SetNote::DuplicateDropped(id));
            return None;
        }
        if self.ignored.contains(&id) {
            self.notes.push(SetNote::OverlapIgnored(id.clone()));
            if self.q.ignored_beats_screen {
                return None;
            }
        }
        self.mentioned.insert(id.clone());
        Some(Icon { id, kind, raw: d })
    }

    fn parse_folder(&mut self, mut d: Dictionary, in_folder: bool) -> Option<Icon> {
        let name = d
            .get("displayName")
            .and_then(Value::as_string)
            .map(str::to_owned);
        let marker = d.get("iconType").and_then(Value::as_string) == Some("folder");
        let children_raw: Vec<Value> = d
            .get("iconLists")
            .and_then(Value::as_array)
            .map(|pages| {
                pages
                    .iter()
                    .flat_map(|p| p.as_array().cloned().unwrap_or_default())
                    .collect()
            })
            .unwrap_or_default();
        if in_folder {
            self.notes.push(SetNote::NestedFolderDropped);
            return None;
        }
        if marker && self.q.icontype_folder_vanishes {
            self.notes.push(SetNote::FolderMarkerDropped {
                name,
                children: children_raw.len(),
            });
            return None;
        }
        // Keep the client's folder page split, but a page past the folder capacity spills.
        let cap = self.old.grid.folder_cells();
        let mut pages: Vec<Vec<Icon>> = Vec::new();
        if let Some(Value::Array(client_pages)) = d.get("iconLists") {
            for p in client_pages {
                let icons: Vec<Icon> = p
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| self.parse_icon(v, true))
                    .collect();
                for chunk in icons.chunks(cap) {
                    pages.push(chunk.to_vec());
                }
            }
        }
        pages.retain(|p| !p.is_empty());
        if pages.is_empty() {
            self.notes.push(SetNote::EmptyFolderDropped);
            return None;
        }
        d.remove("iconLists");
        d.remove("iconType");
        d.remove("listType");
        // Folders have no id on the device (P35). This content-derived id lets pages with folders match
        // their old page; it never reaches the wire.
        let members: Vec<&str> = pages.iter().flatten().map(|c| c.id.as_str()).collect();
        let id = format!(
            "folder:{}:{}",
            name.as_deref().unwrap_or_default(),
            members.join(",")
        );
        Some(Icon {
            id,
            kind: IconKind::Folder(pages),
            raw: d,
        })
    }

    fn serial(&mut self) -> u64 {
        let n = self.new.next_id;
        self.new.next_id += 1;
        n
    }

    fn parse_widget(&mut self, mut d: Dictionary, in_folder: bool) -> Option<Icon> {
        if in_folder {
            self.notes.push(SetNote::MalformedItemDropped);
            return None;
        }
        let str_of =
            |d: &Dictionary, k: &str| d.get(k).and_then(Value::as_string).map(str::to_owned);
        let id = str_of(&d, "displayIdentifier")
            .or_else(|| str_of(&d, "bundleIdentifier"))
            .unwrap_or_else(|| format!("widget:{}", self.serial()));
        if !self.seen.insert(id.clone()) {
            self.notes.push(SetNote::DuplicateDropped(id));
            return None;
        }
        let stack = d.get("elements").is_some_and(|e| e.as_array().is_some());
        let footprint = Footprint::from_grid_size(str_of(&d, "gridSize").as_deref());
        let old = self
            .old
            .all_icons()
            .into_iter()
            .find(|i| i.id == id)
            .and_then(|i| match &i.kind {
                IconKind::Widget(w) => Some(w.clone()),
                _ => None,
            });
        let selected = str_of(&d, "userSelectedElementIdentifier");
        let unique = str_of(&d, "uniqueIdentifier");
        let (mut uid, mut chosen) = (None, None);
        if stack {
            chosen = selected
                .clone()
                .or_else(|| old.as_ref().and_then(|o| o.chosen.clone()));
            if self.q.stack_selection_dropped {
                if chosen.is_some() {
                    self.notes.push(SetNote::StackSelectionReset(id.clone()));
                }
                chosen = None;
            }
        } else {
            let configured = selected.is_some() || old.as_ref().is_some_and(|o| o.uid.is_some());
            if let Some(u) = unique {
                uid = Some(u);
            } else if configured {
                if self.q.widget_without_unique_gets_new_id {
                    let n = self.serial();
                    uid = Some(format!("SIM-REASSIGNED-{n:06}"));
                    self.notes
                        .push(SetNote::WidgetIdReassigned { id: id.clone() });
                } else {
                    uid = old.as_ref().and_then(|o| o.uid.clone()).or(selected);
                }
            }
            d.remove("uniqueIdentifier");
        }
        d.remove("userSelectedElementIdentifier");
        self.mentioned.insert(id.clone());
        Some(Icon {
            id,
            kind: IconKind::Widget(Widget {
                footprint,
                stack,
                uid,
                chosen,
            }),
            raw: d,
        })
    }

    // ---- pages -------------------------------------------------------------------------------

    fn build_page(
        &mut self,
        mut icons: Vec<Icon>,
        uuid: Option<String>,
        pins: BTreeMap<String, u8>,
        out: &mut Vec<Page>,
    ) -> Result<(), Reject> {
        if icons.is_empty() {
            self.notes.push(SetNote::EmptyPageDropped);
            return Ok(());
        }
        let grid = self.old.grid;
        let ids: Vec<&str> = icons.iter().map(|i| i.id.as_str()).collect();
        let same_old = self.old.pages.iter().find(|p| p.ids() == ids);
        let explicit = !pins.is_empty();
        let mut kept_pins = pins;
        let mut cells: BTreeMap<String, u8> = kept_pins.clone();
        if !explicit {
            match same_old {
                Some(old) if !self.q.gaps_close_without_pins => {
                    // Untouched page, no hazard: the gaps stay.
                    cells = old
                        .slots
                        .iter()
                        .map(|s| (s.icon.id.clone(), s.cell))
                        .collect();
                    kept_pins = old.pins.clone();
                }
                Some(old) if old.has_gap(grid.cols()) => {
                    self.notes.push(SetNote::GapsClosed { page: out.len() });
                }
                _ => {}
            }
        }
        kept_pins.retain(|id, _| icons.iter().any(|i| &i.id == id));
        if !explicit && cells.is_empty() {
            self.reflow(&mut icons, out.len());
        }

        let items: Vec<(Footprint, Option<u8>)> = icons
            .iter()
            .map(|i| (i.footprint(), cells.get(&i.id).copied()))
            .collect();
        let fit = place(grid, &items);
        if fit.placed.is_empty() {
            return Err(Reject::Unplaceable(icons[fit.overflow[0]].id.clone()));
        }
        for &i in &fit.bad_pins {
            self.notes.push(SetNote::BadPinIgnored(icons[i].id.clone()));
            kept_pins.remove(&icons[i].id);
        }
        let mut pool: Vec<Option<Icon>> = icons.into_iter().map(Some).collect();
        let slots: Vec<Slot> = fit
            .placed
            .iter()
            .filter_map(|&(cell, i)| pool[i].take().map(|icon| Slot { cell, icon }))
            .collect();
        let leftover: Vec<Icon> = fit
            .overflow
            .iter()
            .filter_map(|&i| pool[i].take())
            .collect();
        let id = uuid.unwrap_or_else(|| self.new.fresh_uuid());
        out.push(Page {
            id,
            slots,
            pins: kept_pins,
            hidden: false,
        });
        if !leftover.is_empty() {
            if self.q.overflow_spills {
                self.notes
                    .push(SetNote::PageOverflowSpilled(leftover.len()));
                return self.build_page(leftover, None, BTreeMap::new(), out);
            }
            self.notes
                .push(SetNote::PageOverflowDropped(leftover.len()));
        }
        Ok(())
    }

    /// P25: on a nearly full page SpringBoard may move widgets (IS `state.py:393-429`). The trigger (20 used
    /// cells) and the new order ("widgets first, in reverse order") are `[sim]` assumptions: no source says
    /// how SpringBoard moves them. Non-widget order never changes.
    fn reflow(&mut self, icons: &mut Vec<Icon>, page: usize) {
        if !self.q.widget_reflow_when_full {
            return;
        }
        let used: u32 = icons
            .iter()
            .map(|i| u32::from(i.footprint().w) * u32::from(i.footprint().h))
            .sum();
        if used < 20 {
            return;
        }
        let before: Vec<String> = icons.iter().map(|i| i.id.clone()).collect();
        let (mut widgets, others): (Vec<Icon>, Vec<Icon>) =
            icons.iter().cloned().partition(Icon::is_widget);
        widgets.reverse();
        widgets.extend(others);
        // `[sim]` assumption: a reorder that would no longer fit the page does not happen.
        let grid = self.old.grid;
        let items: Vec<_> = widgets.iter().map(|i| (i.footprint(), None)).collect();
        if !place(grid, &items).overflow.is_empty() {
            return;
        }
        if widgets.iter().map(|i| &i.id).ne(before.iter()) {
            *icons = widgets;
            self.notes.push(SetNote::WidgetsReflowed { page });
        }
    }

    fn cap_pages(&mut self, pages: &mut Vec<Page>) {
        if let Some(max) = self.q.max_pages {
            let max = usize::from(max);
            if pages.len() > max {
                let dropped = pages.len() - max;
                pages.truncate(max);
                self.notes.push(SetNote::PagesDropped(dropped));
            }
        }
    }

    // ---- what SpringBoard adds back ---------------------------------------------------------

    fn put_back_web(
        &mut self,
        pages: &mut Vec<Page>,
        accounted: &BTreeSet<String>,
        ignored: &BTreeSet<String>,
    ) -> Result<(), Reject> {
        let was_placed = self.old.placed_ids();
        let omitted: Vec<(String, Dictionary)> = self
            .old
            .web_items
            .iter()
            .filter(|(id, _)| was_placed.contains(*id) && !accounted.contains(*id))
            .map(|(id, d)| (id.clone(), d.clone()))
            .collect();
        for id in ignored {
            if self.old.web_items.contains_key(id) && was_placed.contains(id) {
                self.notes.push(SetNote::WebItemLeftScreen(id.clone()));
            }
        }
        let how = self.q.web_item_returns;
        let grid = self.old.grid;
        let mut last_page: Vec<Icon> = Vec::new();
        for (id, dict) in omitted {
            let kind = if dict.contains_key("webClipURL") {
                IconKind::WebClip
            } else {
                IconKind::WebApp
            };
            let icon = Icon {
                id: id.clone(),
                kind,
                raw: dict,
            };
            match how {
                WebReturn::Gone => continue,
                WebReturn::NewLastPage => last_page.push(icon),
                WebReturn::FirstFreeSpot => {
                    let mut icon = Some(icon);
                    pages.iter_mut().any(|p| try_insert(p, &mut icon, grid));
                    last_page.extend(icon);
                }
            }
            self.notes.push(SetNote::WebItemReturned { id, how });
        }
        if !last_page.is_empty() {
            self.build_page(last_page, None, BTreeMap::new(), pages)?;
        }
        Ok(())
    }

    /// An app SpringBoard puts on a page when a write leaves it out. A hidden app counts only in the
    /// dictionary form and only when the profile needs hidden apps in `ignored`.
    fn puts_back(&self, app: &App, list_form: bool) -> bool {
        app.kind.is_home_eligible()
            && (!app.hidden || (!list_form && self.q.hidden_apps_need_ignored))
    }

    fn readd_apps(
        &mut self,
        pages: &mut Vec<Page>,
        accounted: &BTreeSet<String>,
        list_form: bool,
    ) -> Result<(), Reject> {
        let ids: Vec<String> = self
            .old
            .apps
            .values()
            .filter(|a| self.puts_back(a, list_form) && !accounted.contains(&a.bundle))
            .map(|a| a.bundle.clone())
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let readd = if list_form {
            self.q.list_form_readds_apps
        } else {
            self.q.short_ignored_readds
        };
        if !readd {
            self.notes.push(SetNote::UnaccountedToLibrary(ids));
            return Ok(());
        }
        let icons: Vec<Icon> = ids
            .iter()
            .filter_map(|id| self.old.apps.get(id))
            .map(new_icon)
            .collect();
        let note = if list_form {
            SetNote::ListFormReadded(ids)
        } else {
            SetNote::UnaccountedReadded(ids)
        };
        self.notes.push(note);
        match pages.pop() {
            None => self.build_page(icons, None, BTreeMap::new(), pages)?,
            Some(last) => {
                let start = pages.len();
                let cells: BTreeMap<String, u8> = last
                    .slots
                    .iter()
                    .map(|s| (s.icon.id.clone(), s.cell))
                    .collect();
                let mut all: Vec<Icon> = last.slots.into_iter().map(|s| s.icon).collect();
                all.extend(icons);
                self.build_page(all, Some(last.id), cells, pages)?;
                if let Some(p) = pages.get_mut(start) {
                    p.pins = last.pins;
                }
            }
        }
        Ok(())
    }

    fn stray_web_clips(&mut self, pages: &mut [Page]) {
        if !self.q.stray_webclip_after_write || self.new.unreported_web.is_empty() {
            return;
        }
        let grid = self.old.grid;
        let strays = std::mem::take(&mut self.new.unreported_web);
        for dict in strays {
            let Some(id) = dict
                .get("displayIdentifier")
                .and_then(Value::as_string)
                .map(str::to_owned)
            else {
                continue;
            };
            let mut icon = Some(Icon {
                id: id.clone(),
                kind: IconKind::WebClip,
                raw: dict.clone(),
            });
            if pages.iter_mut().any(|p| try_insert(p, &mut icon, grid)) {
                self.new.web_items.insert(id.clone(), dict);
                self.notes.push(SetNote::StrayWebClipPlaced(id));
            } else {
                self.new.unreported_web.push(dict);
            }
        }
    }
}

/// Put `icon` on `page` at the first free cell, keeping every other icon where it is. Returns false (and
/// leaves `icon` in place) if it does not fit.
fn try_insert(page: &mut Page, icon: &mut Option<Icon>, grid: Grid) -> bool {
    let Some(new) = icon.as_ref() else {
        return false;
    };
    let mut items: Vec<(Footprint, Option<u8>)> = page
        .slots
        .iter()
        .map(|s| (s.icon.footprint(), Some(s.cell)))
        .collect();
    items.push((new.footprint(), None));
    let fit = place(grid, &items);
    if !fit.overflow.is_empty() || !fit.bad_pins.is_empty() {
        return false;
    }
    let Some(&(cell, _)) = fit.placed.iter().find(|&&(_, i)| i == items.len() - 1) else {
        return false;
    };
    let Some(new) = icon.take() else {
        return false;
    };
    page.slots.push(Slot { cell, icon: new });
    page.slots.sort_by_key(|s| s.cell);
    true
}

/// The icon SpringBoard builds for an app that a write left unaccounted for.
fn new_icon(app: &App) -> Icon {
    if app.offloaded {
        let mut raw = Dictionary::new();
        raw.insert("displayIdentifier".into(), app.bundle.clone().into());
        Icon {
            id: app.bundle.clone(),
            kind: IconKind::Offloaded,
            raw,
        }
    } else {
        Icon::app(&app.bundle)
    }
}
