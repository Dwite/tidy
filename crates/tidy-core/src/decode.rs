//! `decode` (O§2.5): a raw `getIconState` reply to a typed [`Layout`].
//!
//! Decode is lenient. Device reality never fails it. What does not fit our model gets a lock:
//! a [`PageLock`] on one page, or [`ReadOnly`] on the whole layout. The only `Err` is an error
//! envelope from SpringBoard (G4). Unknown top-level shape or keys make the layout view-only (G3).
//!
//! Work is bounded by the limits [`RawReply::parse_with`] already enforced (G2).
//!
//! Locked pages: the encoder (PR 6) emits them from the source reply, which a `Snapshot`
//! keeps. The layout of a locked page is for viewing only.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use plist::{Dictionary, Value};

use crate::id::{AnonId, DisplayId, FolderKey, ItemId, KeyAlloc, KeysExhausted, PageKey};
use crate::item::{
    Class, DockTile, Folder, FolderName, FolderPage, Icon, IconKind, Opaque, Tile, Widget, anon_id,
    classify, icon_display_id, widget_display_id,
};
use crate::keys::{Score, unambiguous_matches};
use crate::layout::{Grid, Layout, Page, PageLock, Pins, ReadOnly};
use crate::nonempty::NonEmptyVec;
use crate::place::place_page;
use crate::raw::{RawDict, RawReply};

/// Decode failed. The reply is not an icon state.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DecodeError {
    /// SpringBoard answered with an error envelope (G4). The device crate maps this to
    /// `DeviceError::DeviceSaid`.
    #[error("SpringBoard replied with an error: {0}")]
    DeviceSaid(Arc<str>),
    /// The reply has a page or folder that needs a new key, and the session has none left.
    #[error(transparent)]
    KeysExhausted(#[from] KeysExhausted),
    /// [`Session::readback_after_apply`](crate::Session::readback_after_apply) got a reply or a
    /// draft other than the pair [`compare`](crate::compare()) matched. Nothing changed.
    #[error("the reply or the draft is not the pair the readback matched")]
    NotVerified,
}

/// The layout a read takes its page and folder keys from.
#[derive(Clone, Copy)]
pub(crate) enum Prev<'a> {
    /// The first read: every key is fresh.
    None,
    /// G5: a page or folder reuses the key of its unambiguous best match here.
    Matched(&'a Layout),
    /// `compare` matched the read against this layout, so pages and folders correspond by
    /// position: the `i`-th page and the `i`-th folder (in reading order) take its keys.
    Held(&'a Layout),
}

impl<'a> Prev<'a> {
    fn layout(self) -> Option<&'a Layout> {
        match self {
            Prev::None => None,
            Prev::Matched(l) | Prev::Held(l) => Some(l),
        }
    }
}

/// `n` new items take the old item at the same position, while there is one.
fn by_position(n: usize, old: usize) -> Vec<Option<usize>> {
    (0..n).map(|i| (i < old).then_some(i)).collect()
}

/// Where a note applies. `Page` is the 0-based index among the pages of the reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteSite {
    Dock,
    Page(usize),
}

/// Something decode tolerated. Notes never block a read.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeNote {
    /// The top level is not a list, or not a recognized dictionary, or a container is not a list.
    UnknownTopLevelShape,
    /// A top-level dictionary key we do not model (G3).
    UnknownTopLevelKey(Arc<str>),
    DockOverCapacity {
        found: usize,
        slots: u8,
    },
    TooManyPages {
        found: usize,
        max: u8,
    },
    /// Two items shared a display id. Both got an `Anon` id.
    DuplicateId(DisplayId),
    EmptyPageDropped {
        page: usize,
    },
    /// A list entry that is not a dictionary. It is left out of the layout.
    NonDictionaryItem(NoteSite),
    /// A widget or widget-like item in the dock.
    UnsupportedDockItem,
    /// A folder or widget-like item inside a folder. It is kept as an `Unknown` icon.
    UnsupportedFolderChild(NoteSite),
    EmptyFolderPageDropped(NoteSite),
    /// A folder with no usable `iconLists`.
    FolderWithoutPages(NoteSite),
    FolderPageOverCapacity {
        site: NoteSite,
        found: usize,
        slots: u8,
    },
    /// The page does not place on the grid: too many cells, or no free spot for a widget (2-D).
    PageOverCapacity {
        page: usize,
    },
}

/// Top-level keys of the legacy dictionary form that we model (spec §2.2).
/// `listUniqueIdentifiers`, `listMetadata` and `today` are not modeled, so they lock the layout.
const KNOWN_TOP_LEVEL: [&str; 3] = ["buttonBar", "iconLists", "ignored"];

/// The message of a SpringBoard error envelope, if `reply` is one (G4).
///
/// An envelope is a dictionary with an `error` or `Error` key and no state. Spec §1.3.
/// The device crate calls this on the raw reply, before any decode.
pub fn error_envelope(reply: &RawReply) -> Option<Arc<str>> {
    let Value::Dictionary(d) = reply.value() else {
        return None;
    };
    let msg = d.get("error").or_else(|| d.get("Error"))?;
    if d.contains_key("buttonBar") && d.contains_key("iconLists") {
        return None;
    }
    Some(match msg {
        Value::String(s) => Arc::from(s.chars().take(200).collect::<String>()),
        _ => Arc::from("<non-string error value>"),
    })
}

/// What the top level gave us, before any item is read.
struct TopLevel<'a> {
    dock: &'a [Value],
    pages: Vec<(usize, &'a [Value])>,
    unknown_top: bool,
}

fn split_top_level<'a>(root: &'a Value, notes: &mut Vec<DecodeNote>) -> TopLevel<'a> {
    let mut top = TopLevel {
        dock: &[],
        pages: Vec::new(),
        unknown_top: false,
    };
    match root {
        Value::Array(lists) => {
            if lists.is_empty() {
                notes.push(DecodeNote::UnknownTopLevelShape);
                top.unknown_top = true;
            }
            for (i, v) in lists.iter().enumerate() {
                match v {
                    Value::Array(items) if i == 0 => top.dock = items,
                    Value::Array(items) => top.pages.push((i - 1, items)),
                    _ => {
                        notes.push(DecodeNote::UnknownTopLevelShape);
                        top.unknown_top = true;
                    }
                }
            }
        }
        Value::Dictionary(d) => split_legacy_dictionary(d, &mut top, notes),
        _ => {
            notes.push(DecodeNote::UnknownTopLevelShape);
            top.unknown_top = true;
        }
    }
    top
}

fn split_legacy_dictionary<'a>(
    d: &'a Dictionary,
    top: &mut TopLevel<'a>,
    notes: &mut Vec<DecodeNote>,
) {
    for k in d.keys() {
        if !KNOWN_TOP_LEVEL.contains(&k.as_str()) {
            notes.push(DecodeNote::UnknownTopLevelKey(Arc::from(k.as_str())));
            top.unknown_top = true;
        }
    }
    if let Some(Value::Array(items)) = d.get("buttonBar") {
        top.dock = items;
    } else {
        notes.push(DecodeNote::UnknownTopLevelShape);
        top.unknown_top = true;
    }
    if let Some(Value::Array(lists)) = d.get("iconLists") {
        for (i, v) in lists.iter().enumerate() {
            if let Value::Array(items) = v {
                top.pages.push((i, items));
            } else {
                notes.push(DecodeNote::UnknownTopLevelShape);
                top.unknown_top = true;
            }
        }
    } else {
        notes.push(DecodeNote::UnknownTopLevelShape);
        top.unknown_top = true;
    }
}

/// A page before it has a key and a lock.
struct DraftPage {
    source_index: usize,
    tiles: Vec<Tile>,
    /// What decode left out of the model on this page (see `Page::unmodeled`).
    unmodeled: Option<RawDict>,
    /// An item inside broke our model.
    non_model: bool,
}

struct Cx<'g> {
    grid: &'g Grid,
    notes: Vec<DecodeNote>,
    /// Hands out placeholder folder keys. Real keys come from the session's `KeyAlloc`.
    tmp: KeyAlloc,
    /// The entries of the current container (the dock or one page) left out of the model, each
    /// as `[where, entry]`, in reading order.
    dropped: Vec<Value>,
    /// Folders seen so far in the current container. Names the folder of a dropped entry.
    folders: usize,
}

fn icon_of(raw: RawDict, kind: IconKind) -> Icon {
    let id = icon_display_id(&raw).map_or_else(|| anon_id(&raw), ItemId::Display);
    Icon { id, kind, raw }
}

/// Any item as a 1x1 icon of unknown kind. Keeps the dictionary and a stable id.
fn unknown_icon(raw: RawDict) -> Icon {
    let id = widget_display_id(&raw).map_or_else(|| anon_id(&raw), ItemId::Display);
    Icon {
        id,
        kind: IconKind::Unknown,
        raw,
    }
}

impl Cx<'_> {
    fn dict(v: &Value) -> Option<RawDict> {
        v.as_dictionary().map(|d| RawDict::new(d.clone()))
    }

    /// Start a container: the dock or one page.
    fn begin_container(&mut self) {
        self.dropped.clear();
        self.folders = 0;
    }

    /// Record an entry the model leaves out, so a readback still sees it (see `canon`).
    fn drop_entry(&mut self, at: String, entry: Value) {
        self.dropped
            .push(Value::Array(vec![Value::String(at), entry]));
    }

    /// What the current container left out, or `None`.
    fn end_container(&mut self) -> Option<RawDict> {
        (!self.dropped.is_empty()).then(|| {
            let mut wrap = Dictionary::new();
            wrap.insert(
                "dropped".to_owned(),
                Value::Array(std::mem::take(&mut self.dropped)),
            );
            RawDict::new(wrap)
        })
    }

    /// One folder page. `None` when it has no icons. The flag says something broke the model.
    /// `at` names the page for a dropped entry.
    fn folder_page(
        &mut self,
        items: &[Value],
        site: NoteSite,
        at: &str,
    ) -> (Option<FolderPage>, bool) {
        let mut broke = false;
        let mut icons = Vec::with_capacity(items.len());
        for item in items {
            let Some(child) = Self::dict(item) else {
                broke = true;
                self.notes.push(DecodeNote::NonDictionaryItem(site));
                self.drop_entry(at.to_owned(), item.clone());
                continue;
            };
            icons.push(match classify(&child) {
                Class::Icon(kind) => icon_of(child, kind),
                Class::Folder | Class::Widget { .. } | Class::Opaque { .. } => {
                    broke = true;
                    self.notes.push(DecodeNote::UnsupportedFolderChild(site));
                    unknown_icon(child)
                }
            });
        }
        if icons.len() > usize::from(self.grid.folder_page_slots) {
            broke = true;
            self.notes.push(DecodeNote::FolderPageOverCapacity {
                site,
                found: icons.len(),
                slots: self.grid.folder_page_slots,
            });
        }
        let page = NonEmptyVec::new(icons).map(FolderPage);
        if page.is_none() {
            broke = true;
            self.notes.push(DecodeNote::EmptyFolderPageDropped(site));
            self.drop_entry(at.to_owned(), Value::Array(Vec::new()));
        }
        (page, broke)
    }

    /// Returns the folder and whether something inside broke our model.
    fn folder(&mut self, raw: &RawDict, site: NoteSite) -> Result<(Folder, bool), KeysExhausted> {
        let at = format!("folder {}", self.folders);
        self.folders += 1;
        let mut non_model = false;
        let mut pages = Vec::new();
        if let Some(Value::Array(lists)) = raw.get("iconLists") {
            for (i, list) in lists.iter().enumerate() {
                let page_at = format!("{at} page {i}");
                let Value::Array(items) = list else {
                    non_model = true;
                    self.notes.push(DecodeNote::FolderWithoutPages(site));
                    self.drop_entry(page_at, list.clone());
                    continue;
                };
                let (page, broke) = self.folder_page(items, site, &page_at);
                non_model |= broke;
                if let Some(p) = page {
                    pages.push(p);
                }
            }
        } else {
            non_model = true;
            self.notes.push(DecodeNote::FolderWithoutPages(site));
            let lists = raw.get("iconLists").cloned();
            self.drop_entry(at.clone(), lists.unwrap_or(Value::Boolean(false)));
        }
        // `iconLists: []`. `Layout::new` refuses a folder with no page, so it is outside the model.
        if pages.is_empty() && !non_model {
            non_model = true;
            self.notes.push(DecodeNote::FolderWithoutPages(site));
            self.drop_entry(at, Value::Array(Vec::new()));
        }

        let custom = match raw.get("displayName") {
            Some(Value::String(s)) => Some(Arc::<str>::from(s.as_str())),
            _ => None,
        };
        let name = match &custom {
            Some(s) => FolderName::Custom(s.clone()),
            None => FolderName::Default {
                default_display_name: raw.get_str("defaultDisplayName").map(Arc::from),
            },
        };
        let mut drop = vec!["iconLists", "listType", "iconType"];
        if custom.is_some() {
            drop.push("displayName");
        }
        let folder = Folder {
            key: self.tmp.folder()?,
            name,
            pages,
            rest: raw.without_keys(&drop),
            key_order: raw.keys().map(str::to_owned).collect(),
        };
        Ok((folder, non_model))
    }

    fn tile(&mut self, raw: RawDict, site: NoteSite) -> Result<(Tile, bool), KeysExhausted> {
        Ok(match classify(&raw) {
            Class::Folder => {
                let (f, nm) = self.folder(&raw, site)?;
                (Tile::Folder(f), nm)
            }
            Class::Widget {
                display,
                size,
                body,
            } => {
                let id = ItemId::Display(display.clone());
                (
                    Tile::Widget(Widget {
                        id,
                        display,
                        size,
                        body,
                        raw,
                    }),
                    false,
                )
            }
            Class::Opaque { footprint } => {
                let id = widget_display_id(&raw).map_or_else(|| anon_id(&raw), ItemId::Display);
                (Tile::Opaque(Opaque { id, footprint, raw }), false)
            }
            Class::Icon(kind) => (Tile::Icon(icon_of(raw, kind)), false),
        })
    }

    /// The dock cannot hold widgets or opaque items. Returns the tile and whether it broke the model.
    fn dock_tile(&mut self, raw: RawDict) -> Result<(DockTile, bool), KeysExhausted> {
        Ok(match classify(&raw) {
            Class::Folder => {
                let (f, nm) = self.folder(&raw, NoteSite::Dock)?;
                (DockTile::Folder(f), nm)
            }
            Class::Icon(kind) => (DockTile::Icon(icon_of(raw, kind)), false),
            Class::Widget { .. } | Class::Opaque { .. } => {
                self.notes.push(DecodeNote::UnsupportedDockItem);
                (DockTile::Icon(unknown_icon(raw)), true)
            }
        })
    }
}

/// Call `f` on every item id and its raw dictionary, in reading order. Folder icons included.
/// A folder's own id comes from its key, so it is not visited.
fn visit_ids(
    dock: &mut [DockTile],
    pages: &mut [DraftPage],
    f: &mut dyn FnMut(&mut ItemId, &RawDict),
) {
    fn folder(fo: &mut Folder, f: &mut dyn FnMut(&mut ItemId, &RawDict)) {
        for p in &mut fo.pages {
            for i in p.icons_mut() {
                f(&mut i.id, &i.raw);
            }
        }
    }
    for t in dock {
        match t {
            DockTile::Icon(i) => f(&mut i.id, &i.raw),
            DockTile::Folder(fo) => folder(fo, f),
        }
    }
    for p in pages {
        for t in &mut p.tiles {
            match t {
                Tile::Icon(i) => f(&mut i.id, &i.raw),
                Tile::Folder(fo) => folder(fo, f),
                Tile::Widget(w) => f(&mut w.id, &w.raw),
                Tile::Opaque(o) => f(&mut o.id, &o.raw),
            }
        }
    }
}

/// Make every `ItemId` in the layout unique.
///
/// A display id seen twice becomes `Anon` on both items. Identical `Anon` items get distinct
/// occurrence indexes in reading order.
fn dedupe_ids(dock: &mut [DockTile], pages: &mut [DraftPage], notes: &mut Vec<DecodeNote>) {
    let mut counts: HashMap<DisplayId, usize> = HashMap::new();
    visit_ids(dock, pages, &mut |id, _| {
        if let ItemId::Display(d) = id {
            *counts.entry(d.clone()).or_default() += 1;
        }
    });
    let mut reported: HashSet<DisplayId> = HashSet::new();
    let mut occurrences: HashMap<[u8; 12], u32> = HashMap::new();
    visit_ids(dock, pages, &mut |id, raw| {
        let base = match id {
            ItemId::Display(d) if counts.get(d).copied().unwrap_or(0) > 1 => {
                if reported.insert(d.clone()) {
                    notes.push(DecodeNote::DuplicateId(d.clone()));
                }
                AnonId::from_hash(raw.content_hash(), 0).base()
            }
            ItemId::Anon(a) => a.base(),
            _ => return,
        };
        let n = occurrences.entry(base).or_default();
        *id = ItemId::Anon(AnonId::from_base(base, *n));
        *n += 1;
    });
}

fn for_each_folder_mut(
    dock: &mut [DockTile],
    pages: &mut [DraftPage],
    f: &mut dyn FnMut(&mut Folder),
) {
    for t in dock {
        if let DockTile::Folder(fo) = t {
            f(fo);
        }
    }
    for p in pages {
        for t in &mut p.tiles {
            if let Tile::Folder(fo) = t {
                f(fo);
            }
        }
    }
}

fn folder_members(f: &Folder) -> HashSet<ItemId> {
    f.icons().map(|i| i.id.clone()).collect()
}

fn page_members(tiles: &[Tile]) -> HashSet<ItemId> {
    tiles.iter().map(Tile::id).collect()
}

/// Folders of a finished layout, in reading order, for key matching.
fn folders_of<'a>(
    dock: &'a [DockTile],
    pages: impl Iterator<Item = &'a [Tile]>,
) -> Vec<&'a Folder> {
    let mut out: Vec<&Folder> = dock
        .iter()
        .filter_map(|t| {
            if let DockTile::Folder(f) = t {
                Some(f)
            } else {
                None
            }
        })
        .collect();
    for tiles in pages {
        out.extend(tiles.iter().filter_map(|t| {
            if let Tile::Folder(f) = t {
                Some(f)
            } else {
                None
            }
        }));
    }
    out
}

/// G5: map each placeholder folder key to a reused key or a fresh one.
fn assign_folder_keys(
    dock: &mut [DockTile],
    pages: &mut [DraftPage],
    prev: Prev<'_>,
    keys: &mut KeyAlloc,
) -> Result<(), KeysExhausted> {
    let new_info: Vec<(FolderKey, FolderName, HashSet<ItemId>)> =
        folders_of(dock, pages.iter().map(|p| p.tiles.as_slice()))
            .into_iter()
            .map(|f| (f.key, f.name.clone(), folder_members(f)))
            .collect();
    let old_info: Vec<(FolderKey, FolderName, HashSet<ItemId>)> = prev
        .layout()
        .map(|l| {
            folders_of(l.dock(), l.pages().iter().map(|p| p.tiles()))
                .into_iter()
                .map(|f| (f.key, f.name.clone(), folder_members(f)))
                .collect()
        })
        .unwrap_or_default();
    let matches = if let Prev::Held(_) = prev {
        by_position(new_info.len(), old_info.len())
    } else {
        unambiguous_matches(new_info.len(), old_info.len(), |i, j| {
            let s = Score::of(
                &new_info[i].2,
                &old_info[j].2,
                new_info[i].1 == old_info[j].1,
            );
            (s.strong_overlap() || s.named_overlap()).then_some(s)
        })
    };
    let mapping: HashMap<FolderKey, FolderKey> = new_info
        .iter()
        .zip(matches)
        .map(|((tmp, _, _), m)| {
            Ok((
                *tmp,
                m.map_or_else(|| keys.folder(), |j| Ok(old_info[j].0))?,
            ))
        })
        .collect::<Result<_, KeysExhausted>>()?;
    for_each_folder_mut(dock, pages, &mut |f| {
        if let Some(k) = mapping.get(&f.key) {
            f.key = *k;
        }
    });
    Ok(())
}

/// The lock of a page, and whether it needs a note for overflowing the grid.
fn page_lock(tiles: &[Tile], non_model: bool, grid: &Grid) -> (Option<PageLock>, bool) {
    let unsized_item = tiles.iter().find_map(|t| match t {
        Tile::Opaque(o) if o.footprint.is_none() => Some(o.id.clone()),
        _ => None,
    });
    if let Some(id) = unsized_item {
        return (Some(PageLock::UnknownFootprint(id)), false);
    }
    if non_model {
        return (Some(PageLock::DoesNotFitModel), false);
    }
    // Linear cell count is necessary, not sufficient (P16). Placement is 2-D.
    if place_page(grid, tiles, &Pins::default()).is_err() {
        return (Some(PageLock::DoesNotFitModel), true);
    }
    (None, false)
}

/// Decode a reply. See the module docs for what is lenient and what is not.
///
/// `prev` and `keys` carry folder and page identity across reads (G5): a key of `prev` is
/// reused, or a fresh one comes from `keys`. Only [`Session`](crate::Session) calls this, with
/// the layout to take keys from and its own allocator.
pub(crate) fn decode(
    reply: &RawReply,
    grid: Arc<Grid>,
    prev: Prev<'_>,
    keys: &mut KeyAlloc,
) -> Result<(Layout, Vec<DecodeNote>), DecodeError> {
    if let Some(msg) = error_envelope(reply) {
        return Err(DecodeError::DeviceSaid(msg));
    }
    let mut notes = Vec::new();
    let top = split_top_level(reply.value(), &mut notes);
    let mut cx = Cx {
        grid: &grid,
        notes,
        tmp: KeyAlloc::new(),
        dropped: Vec::new(),
        folders: 0,
    };

    // Items.
    let mut dock_model_break = false;
    let mut dock: Vec<DockTile> = Vec::with_capacity(top.dock.len());
    cx.begin_container();
    for item in top.dock {
        let Some(raw) = Cx::dict(item) else {
            cx.notes.push(DecodeNote::NonDictionaryItem(NoteSite::Dock));
            cx.drop_entry("item".to_owned(), item.clone());
            dock_model_break = true;
            continue;
        };
        let (t, broke) = cx.dock_tile(raw)?;
        dock_model_break |= broke;
        dock.push(t);
    }
    let dock_unmodeled = cx.end_container();
    let mut drafts: Vec<DraftPage> = Vec::with_capacity(top.pages.len());
    for (source_index, items) in &top.pages {
        let site = NoteSite::Page(*source_index);
        let mut tiles = Vec::with_capacity(items.len());
        let mut non_model = false;
        cx.begin_container();
        for item in *items {
            let Some(raw) = Cx::dict(item) else {
                cx.notes.push(DecodeNote::NonDictionaryItem(site));
                cx.drop_entry("item".to_owned(), item.clone());
                non_model = true;
                continue;
            };
            let (t, broke) = cx.tile(raw, site)?;
            non_model |= broke;
            tiles.push(t);
        }
        if items.is_empty() {
            cx.notes.push(DecodeNote::EmptyPageDropped {
                page: *source_index,
            });
            continue;
        }
        drafts.push(DraftPage {
            source_index: *source_index,
            tiles,
            unmodeled: cx.end_container(),
            non_model,
        });
    }

    // Identity.
    let mut notes = std::mem::take(&mut cx.notes);
    dedupe_ids(&mut dock, &mut drafts, &mut notes);
    assign_folder_keys(&mut dock, &mut drafts, prev, keys)?;
    let pages = build_pages(drafts, prev, keys, &grid, &mut notes)?;

    // `==` compares raw dictionaries with `RawDict::same_repr`, so a dock that differs only in
    // key order or a real's sign is not reused.
    let dock = match prev.layout() {
        Some(p) if **p.dock_arc() == dock => p.dock_arc().clone(),
        _ => Arc::new(dock),
    };

    // Limits that make the layout view-only.
    if dock.len() > usize::from(grid.dock_slots) {
        notes.push(DecodeNote::DockOverCapacity {
            found: dock.len(),
            slots: grid.dock_slots,
        });
    }
    if pages.len() > usize::from(grid.max_pages) {
        notes.push(DecodeNote::TooManyPages {
            found: pages.len(),
            max: grid.max_pages,
        });
    }
    let grid_mismatch =
        dock.len() > usize::from(grid.dock_slots) || pages.len() > usize::from(grid.max_pages);
    let read_only = if top.unknown_top {
        Some(ReadOnly::UnknownTopLevel)
    } else if grid_mismatch {
        Some(ReadOnly::GridMismatch)
    } else if dock_model_break {
        Some(ReadOnly::DockDoesNotFitModel)
    } else {
        None
    };

    Ok((
        Layout::from_decoded(grid, dock, pages, read_only, dock_unmodeled),
        notes,
    ))
}

/// Give each draft page a lock and a key (G5), and reuse unchanged pages from `prev`.
///
/// A page with no tiles has no members to match on. It reuses a key only when the entries
/// decode left out are the same as the old page's.
fn build_pages(
    drafts: Vec<DraftPage>,
    prev: Prev<'_>,
    keys: &mut KeyAlloc,
    grid: &Grid,
    notes: &mut Vec<DecodeNote>,
) -> Result<Vec<Arc<Page>>, KeysExhausted> {
    let new_members: Vec<HashSet<ItemId>> = drafts.iter().map(|d| page_members(&d.tiles)).collect();
    let new_unmodeled: Vec<Option<RawDict>> = drafts.iter().map(|d| d.unmodeled.clone()).collect();
    // Every decoded page counts (decode skips `[]`), so only the old side can have empty pages.
    let old_pages: Vec<&Arc<Page>> = prev
        .layout()
        .map(|l| l.pages().iter().filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    let old_members: Vec<HashSet<ItemId>> =
        old_pages.iter().map(|p| page_members(p.tiles())).collect();
    let matches = if let Prev::Held(_) = prev {
        by_position(drafts.len(), old_pages.len())
    } else {
        unambiguous_matches(drafts.len(), old_pages.len(), |i, j| {
            let s = Score::of(&new_members[i], &old_members[j], false);
            let eligible = if s.both_empty() {
                new_unmodeled[i].is_some() && new_unmodeled[i] == old_pages[j].unmodeled
            } else {
                s.strong_overlap()
            };
            eligible.then_some(s)
        })
    };
    drafts
        .into_iter()
        .zip(new_unmodeled)
        .zip(matches)
        .map(|((d, unmodeled), m)| {
            let (lock, overflow) = page_lock(&d.tiles, d.non_model, grid);
            if overflow {
                notes.push(DecodeNote::PageOverCapacity {
                    page: d.source_index,
                });
            }
            let key: PageKey = m.map_or_else(|| keys.page(), |j| Ok(old_pages[j].key()))?;
            let page = Page {
                key,
                tiles: d.tiles,
                pins: Pins::default(),
                lock,
                unmodeled,
            };
            // `==` compares raw dictionaries with `RawDict::same_repr` (see the dock above).
            Ok(match m {
                Some(j) if **old_pages[j] == page => old_pages[j].clone(),
                _ => Arc::new(page),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;

    fn reply(body: &str) -> RawReply {
        RawReply::parse(Bytes::from(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">{body}</plist>"
        )))
        .unwrap()
    }

    fn run(body: &str) -> (Layout, Vec<DecodeNote>) {
        decode(
            &reply(body),
            Arc::new(Grid::default()),
            Prev::None,
            &mut KeyAlloc::new(),
        )
        .unwrap()
    }

    #[test]
    fn empty_array_is_unknown_top_level() {
        let (l, notes) = run("<array/>");
        assert_eq!(l.read_only(), Some(&ReadOnly::UnknownTopLevel));
        assert!(notes.contains(&DecodeNote::UnknownTopLevelShape));
    }

    #[test]
    fn dock_only_list_is_fine() {
        let (l, _) = run("<array><array/></array>");
        assert_eq!(l.read_only(), None);
        assert!(l.dock().is_empty() && l.pages().is_empty());
    }

    #[test]
    fn scalar_top_level_is_view_only_not_an_error() {
        let (l, _) = run("<string>hello</string>");
        assert_eq!(l.read_only(), Some(&ReadOnly::UnknownTopLevel));
    }

    #[test]
    fn error_envelope_is_distinct() {
        let r = reply("<dict><key>error</key><string>InvalidService</string></dict>");
        let e = decode(
            &r,
            Arc::new(Grid::default()),
            Prev::None,
            &mut KeyAlloc::new(),
        )
        .unwrap_err();
        assert_eq!(e, DecodeError::DeviceSaid(Arc::from("InvalidService")));
        let r = reply("<dict><key>Error</key><integer>5</integer></dict>");
        assert!(matches!(
            decode(
                &r,
                Arc::new(Grid::default()),
                Prev::None,
                &mut KeyAlloc::new()
            ),
            Err(DecodeError::DeviceSaid(_))
        ));
    }

    #[test]
    fn error_key_next_to_state_is_not_an_envelope() {
        let r = reply(
            "<dict><key>buttonBar</key><array/><key>iconLists</key><array/>\
             <key>error</key><string>x</string></dict>",
        );
        assert_eq!(error_envelope(&r), None);
        let (l, notes) = decode(
            &r,
            Arc::new(Grid::default()),
            Prev::None,
            &mut KeyAlloc::new(),
        )
        .unwrap();
        assert_eq!(l.read_only(), Some(&ReadOnly::UnknownTopLevel));
        assert!(notes.contains(&DecodeNote::UnknownTopLevelKey(Arc::from("error"))));
    }

    #[test]
    fn long_error_text_is_truncated() {
        let long = "x".repeat(5000);
        let r = reply(&format!(
            "<dict><key>error</key><string>{long}</string></dict>"
        ));
        assert_eq!(error_envelope(&r).unwrap().len(), 200);
    }
}
