//! Canonical form and fingerprint of a layout (O§6, spec §8.1, §8.5).
//!
//! [`canon`] reduces a [`Layout`] to structural keys: the dock and the pages. It leaves out
//! dates, versions, `iconModDate`, the selection of a stack (P14), pins (P18), the session keys
//! of pages and folders, the grid, and the raw bytes. [`fingerprint`] hashes the canonical form.
//!
//! The canonical form keys pages and folders across reads (G5), stamps plans and backups, and
//! names what a readback mismatch holds. It never decides that a readback matches: that is
//! [`Session::compare_readback`](crate::Session::compare_readback), on the raw trees.
//!
//! Rules that hold for the canonical form:
//!
//! - Empty pages are dropped (P17), so a read and a draft compare without them.
//! - A page with pins lists its tiles in screen order (P19): sorted by the cell
//!   [`place_page`] gives each tile. Other pages list their tiles as they are. A read has no pins
//!   (P18), and the phone lists a page in screen order, so both sides use one order.
//! - Unmodeled content is exact. A container (the dock or one page, its folders included) that
//!   holds something decode does not fully model (a bare string, a widget-like entry in a folder
//!   or the dock, an empty or malformed folder page) ends with one [`CanonKey::Exact`] key: a
//!   hash of all its raw entries, in order, with dictionary keys sorted and values typed. The
//!   top-level entries decode does not know (G3) are kept the same way, in [`Canon::top`].
//! - An opaque item keys on its id, its footprint when it has one, and its raw content.
//! - A folder key holds the folder name (`displayName`, else `""`) and the keys of its pages. A
//!   folder without a `displayName` and one named `""` have the same key, as in IS.
//! - An item with no usable display id has an [`ItemId::Anon`] id, which is a hash of its raw
//!   dictionary. The hash leaves out `iconModDate`, so the phone's new `iconModDate` keeps the
//!   id. Every raw hash here leaves it out the same way, and keeps every other date.
//! - A single widget keys on the id it answers to (RJ): `uniqueIdentifier`, else
//!   `userSelectedElementIdentifier`. A stack keys on its elements, never on its selection (P14).
//!   A single widget and a stack with no elements are different keys.

use std::fmt;

use sha2::{Digest, Sha256};

use crate::id::{BundleId, DisplayId, ItemId};
use crate::item::{DockTile, Folder, Icon, IconKind, Shape, Tile, Widget, WidgetBody, WidgetSize};
use crate::layout::{Exact, Grid, Layout, Page};
use crate::place::place_page;
use crate::raw::RawDict;
use crate::text::PrivateText;

/// Kind of a leaf item in a canonical key. A web app and an app differ (P8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum KindTag {
    App,
    Offloaded,
    WebClip,
    WebApp,
    /// An icon of an unrecognised shape.
    Unknown,
}

impl KindTag {
    fn byte(self) -> u8 {
        match self {
            KindTag::App => 0,
            KindTag::Offloaded => 1,
            KindTag::WebClip => 2,
            KindTag::WebApp => 3,
            KindTag::Unknown => 4,
        }
    }
}

/// One element of a widget stack, or the identity of a widget body (spec §8.1).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ElemKey {
    pub unique: Option<PrivateText>,
    pub bundle: Option<PrivateText>,
    pub display: Option<PrivateText>,
    pub widget: Option<PrivateText>,
    pub container: Option<PrivateText>,
}

/// Structural key of one item (spec §8.1, plus the widget-id rule of RJ).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CanonKey {
    /// `name` is `displayName`, or `""`. `pages` are the folder pages, each a list of leaf keys.
    Folder {
        name: PrivateText,
        pages: Vec<Vec<CanonKey>>,
    },
    /// A single widget or a stack. `kind` is `widgetIdentifier`.
    Widget {
        id: DisplayId,
        size: WidgetSize,
        kind: Option<PrivateText>,
        container: Option<BundleId>,
        body: WidgetKey,
    },
    /// A widget-like item we cannot model (P37). `footprint` is `None` when it has no known size.
    /// `raw` is the content hash of its dictionary.
    Opaque {
        id: ItemId,
        footprint: Option<Shape>,
        raw: u128,
    },
    Other {
        kind: KindTag,
        id: ItemId,
    },
    /// The container (the dock or one page, folders included) holds something decode does not
    /// fully model. The hash of all its raw entries, in order. Always last in its list.
    Exact(u128),
}

/// What tells two widgets with one display id apart.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WidgetKey {
    /// The id the widget answers to: `uniqueIdentifier`, else `userSelectedElementIdentifier`
    /// (RJ). `None` when it has neither.
    Single(Option<PrivateText>),
    /// The exact `uniqueIdentifier` of the stack and the ids of every element. The selection is
    /// left out (P14).
    Stack {
        unique: Option<PrivateText>,
        elements: Vec<ElemKey>,
    },
}

/// The canonical form of a layout: the dock and every non-empty page, in order. The default is
/// the form of an empty layout.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Canon {
    top: Option<u128>,
    dock: Vec<CanonKey>,
    pages: Vec<Vec<CanonKey>>,
}

impl Canon {
    /// The hash of the top-level entries decode does not know (G3), or `None`.
    pub fn top(&self) -> Option<u128> {
        self.top
    }

    pub fn dock(&self) -> &[CanonKey] {
        &self.dock
    }

    pub fn pages(&self) -> &[Vec<CanonKey>] {
        &self.pages
    }
}

/// SHA-256 of a canonical form. Not bound to a device (spec §8.5, P29).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The value of 64 hex digits, as [`Fingerprint::to_hex`] writes it.
    pub fn from_hex(s: &str) -> Option<Self> {
        crate::journal::hex32(s).map(Self)
    }

    /// 64 lowercase hex digits.
    pub fn to_hex(&self) -> String {
        use fmt::Write;
        self.0.iter().fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }

    /// The first 8 hex digits, as a backup id uses them (O§2.1).
    pub fn short(&self) -> String {
        self.to_hex()[..8].to_owned()
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({})", self.short())
    }
}

/// The canonical form of `l`. See the module docs for what it keeps and what it drops.
pub fn canon(l: &Layout) -> Canon {
    let with_exact = |mut keys: Vec<CanonKey>, exact: Option<&Exact>| {
        keys.extend(exact.map(|e| CanonKey::Exact(e.hash)));
        keys
    };
    Canon {
        top: l.top_exact().map(|e| e.hash),
        dock: with_exact(l.dock().iter().map(dock_key).collect(), l.dock_exact()),
        pages: non_empty(l)
            .map(|p| {
                with_exact(
                    screen_order(l.grid(), p)
                        .into_iter()
                        .map(tile_key)
                        .collect(),
                    p.exact.as_ref(),
                )
            })
            .collect(),
    }
}

/// The fingerprint of one page alone: its canonical keys, as [`canon`] lists them, hashed as
/// a layout with no dock and this one page. A read of the page and a draft of it (pins or not)
/// give the same value when [`canon`] keys them the same.
pub(crate) fn page_fingerprint(grid: &Grid, p: &Page) -> Fingerprint {
    let mut keys: Vec<CanonKey> = screen_order(grid, p).into_iter().map(tile_key).collect();
    keys.extend(p.exact.as_ref().map(|e| CanonKey::Exact(e.hash)));
    fingerprint(&Canon {
        top: None,
        dock: Vec::new(),
        pages: vec![keys],
    })
}

/// The fingerprint of one folder: its name and the keys of its pages, as a list of one key. A
/// folder key (a session number) is not in it.
pub(crate) fn folder_fingerprint(f: &Folder) -> Fingerprint {
    fingerprint(&Canon {
        top: None,
        dock: vec![folder_key(f)],
        pages: Vec::new(),
    })
}

/// The pages that count: the ones that are not empty (P17).
pub(crate) fn non_empty(l: &Layout) -> impl Iterator<Item = &Page> {
    l.pages().iter().map(|p| &**p).filter(|p| !p.is_empty())
}

/// The tiles of `p` in screen order: sorted by their anchor cell when the page has pins (P19),
/// otherwise as listed. A page that does not place keeps its list order.
pub(crate) fn screen_order<'a>(grid: &Grid, p: &'a Page) -> Vec<&'a Tile> {
    let tiles = p.tiles();
    if !p.pins().is_empty()
        && let Ok(cells) = place_page(grid, tiles, p.pins())
    {
        let mut order: Vec<usize> = (0..tiles.len()).collect();
        order.sort_by_key(|&i| cells[i].get());
        return order.into_iter().map(|i| &tiles[i]).collect();
    }
    tiles.iter().collect()
}

pub(crate) fn dock_key(t: &DockTile) -> CanonKey {
    match t {
        DockTile::Icon(i) => icon_key(i),
        DockTile::Folder(f) => folder_key(f),
    }
}

pub(crate) fn tile_key(t: &Tile) -> CanonKey {
    match t {
        Tile::Icon(i) => icon_key(i),
        Tile::Folder(f) => folder_key(f),
        Tile::Widget(w) => widget_key(w),
        Tile::Opaque(o) => CanonKey::Opaque {
            id: o.id().clone(),
            footprint: o.footprint(),
            raw: o.raw().content_hash(),
        },
    }
}

pub(crate) fn icon_tag(i: &Icon) -> KindTag {
    match i.kind() {
        IconKind::App { .. } => KindTag::App,
        IconKind::Offloaded => KindTag::Offloaded,
        IconKind::WebClip => KindTag::WebClip,
        IconKind::WebApp { .. } => KindTag::WebApp,
        IconKind::Unknown => KindTag::Unknown,
    }
}

fn icon_key(i: &Icon) -> CanonKey {
    CanonKey::Other {
        kind: icon_tag(i),
        id: i.id().clone(),
    }
}

fn folder_key(f: &Folder) -> CanonKey {
    let name = match f.name() {
        crate::item::FolderName::Custom(n) => n.clone(),
        crate::item::FolderName::Default { .. } => PrivateText::from(""),
    };
    CanonKey::Folder {
        name,
        pages: f
            .pages()
            .iter()
            .map(|p| p.icons().map(icon_key).collect())
            .collect(),
    }
}

fn raw_str(raw: &RawDict, key: &str) -> Option<PrivateText> {
    raw.get_str(key).map(PrivateText::from)
}

fn widget_key(w: &Widget) -> CanonKey {
    let raw = w.raw();
    let body = match w.body() {
        WidgetBody::Single { unique, selected } => {
            WidgetKey::Single(unique.clone().or_else(|| selected.clone()))
        }
        WidgetBody::Stack { elements, .. } => WidgetKey::Stack {
            unique: raw_str(raw, "uniqueIdentifier"),
            elements: elements
                .iter()
                .map(|e| ElemKey {
                    unique: raw_str(e, "uniqueIdentifier"),
                    bundle: raw_str(e, "bundleIdentifier"),
                    display: raw_str(e, "displayIdentifier"),
                    widget: raw_str(e, "widgetIdentifier"),
                    container: raw_str(e, "containerBundleIdentifier"),
                })
                .collect(),
        },
    };
    CanonKey::Widget {
        id: w.display().clone(),
        size: w.size(),
        kind: raw_str(raw, "widgetIdentifier"),
        container: raw
            .get_str("containerBundleIdentifier")
            .and_then(|s| BundleId::parse(s).ok()),
        body,
    }
}

/// SHA-256 over a length-prefixed binary encoding of the canonical form (not JSON).
///
/// Every string and list is written with a `u64` little-endian length, every enum with a tag
/// byte, and the encoding starts with a version byte, so no two forms share an encoding. A
/// [`Canon::top`] hash comes last, only when there is one.
pub fn fingerprint(c: &Canon) -> Fingerprint {
    let mut h = Sha256::new();
    h.update([ENCODING_VERSION]);
    put_keys(&mut h, &c.dock);
    put_len(&mut h, c.pages.len());
    for p in &c.pages {
        put_keys(&mut h, p);
    }
    if let Some(top) = c.top {
        h.update([5]);
        h.update(top.to_le_bytes());
    }
    Fingerprint(h.finalize().into())
}

const ENCODING_VERSION: u8 = 1;

fn put_len(h: &mut Sha256, n: usize) {
    h.update((n as u64).to_le_bytes());
}

fn put_str(h: &mut Sha256, s: &str) {
    put_len(h, s.len());
    h.update(s.as_bytes());
}

fn put_opt(h: &mut Sha256, s: Option<&str>) {
    match s {
        None => h.update([0]),
        Some(s) => {
            h.update([1]);
            put_str(h, s);
        }
    }
}

fn put_keys(h: &mut Sha256, keys: &[CanonKey]) {
    put_len(h, keys.len());
    for k in keys {
        put_key(h, k);
    }
}

fn put_id(h: &mut Sha256, id: &ItemId) {
    match id {
        ItemId::Display(d) => {
            h.update([0]);
            put_str(h, d.as_str());
        }
        ItemId::Folder(k) => {
            h.update([1]);
            h.update(k.get().to_le_bytes());
        }
        ItemId::Anon(a) => {
            h.update([2]);
            h.update(a.as_bytes());
        }
    }
}

fn widget_size_byte(s: WidgetSize) -> u8 {
    match s {
        WidgetSize::Small => 0,
        WidgetSize::Medium => 1,
        WidgetSize::Large => 2,
        WidgetSize::ExtraLarge => 3,
    }
}

fn put_key(h: &mut Sha256, k: &CanonKey) {
    match k {
        CanonKey::Folder { name, pages } => {
            h.update([0]);
            put_str(h, name.as_str());
            put_len(h, pages.len());
            for p in pages {
                put_keys(h, p);
            }
        }
        CanonKey::Widget {
            id,
            size,
            kind,
            container,
            body,
        } => {
            h.update([1]);
            put_str(h, id.as_str());
            h.update([widget_size_byte(*size)]);
            put_opt(h, kind.as_ref().map(PrivateText::as_str));
            put_opt(h, container.as_ref().map(BundleId::as_str));
            match body {
                WidgetKey::Single(unique) => {
                    h.update([0]);
                    put_opt(h, unique.as_ref().map(PrivateText::as_str));
                }
                WidgetKey::Stack { unique, elements } => {
                    h.update([1]);
                    put_opt(h, unique.as_ref().map(PrivateText::as_str));
                    put_len(h, elements.len());
                    for e in elements {
                        put_opt(h, e.unique.as_ref().map(PrivateText::as_str));
                        put_opt(h, e.bundle.as_ref().map(PrivateText::as_str));
                        put_opt(h, e.display.as_ref().map(PrivateText::as_str));
                        put_opt(h, e.widget.as_ref().map(PrivateText::as_str));
                        put_opt(h, e.container.as_ref().map(PrivateText::as_str));
                    }
                }
            }
        }
        CanonKey::Other { kind, id } => {
            h.update([2, kind.byte()]);
            put_id(h, id);
        }
        CanonKey::Opaque { id, footprint, raw } => {
            h.update([3]);
            put_id(h, id);
            h.update(raw.to_le_bytes());
            h.update([match footprint {
                None => 0,
                Some(Shape::S1x1) => 1,
                Some(Shape::W2x2) => 2,
                Some(Shape::W4x2) => 3,
                Some(Shape::W4x4) => 4,
            }]);
        }
        CanonKey::Exact(hash) => {
            h.update([4]);
            h.update(hash.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::id::KeyAlloc;
    use crate::item::WidgetSize;
    use crate::layout::Pins;
    use crate::testkit::{apps_page, dock, folder, icon, id, layout, page, wid};

    #[test]
    fn same_layout_same_canon_and_fingerprint() {
        let mut k = KeyAlloc::new();
        let l = layout(dock(&[1, 2]), vec![apps_page(&mut k, 10, 5)]);
        assert_eq!(canon(&l), canon(&l.clone()));
        assert_eq!(fingerprint(&canon(&l)), fingerprint(&canon(&l)));
    }

    #[test]
    fn page_and_folder_keys_do_not_matter() {
        let mut k1 = KeyAlloc::new();
        let a = layout(dock(&[1]), vec![apps_page(&mut k1, 10, 3)]);
        let mut k2 = KeyAlloc::new();
        let _burn = k2.page().unwrap();
        let b = layout(dock(&[1]), vec![apps_page(&mut k2, 10, 3)]);
        assert_ne!(a.pages()[0].key(), b.pages()[0].key());
        assert_eq!(canon(&a), canon(&b));
    }

    #[test]
    fn order_changes_the_fingerprint() {
        let mut k = KeyAlloc::new();
        let a = layout(vec![], vec![page(&mut k, vec![icon(1), icon(2), icon(3)])]);
        let b = layout(vec![], vec![page(&mut k, vec![icon(1), icon(3), icon(2)])]);
        assert_ne!(fingerprint(&canon(&a)), fingerprint(&canon(&b)));
    }

    #[test]
    fn empty_pages_are_dropped() {
        let mut k = KeyAlloc::new();
        let a = layout(vec![], vec![apps_page(&mut k, 1, 2)]);
        let b = layout(vec![], vec![page(&mut k, vec![]), apps_page(&mut k, 1, 2)]);
        assert_eq!(canon(&a), canon(&b));
    }

    #[test]
    fn dock_and_page_do_not_collide() {
        let mut k = KeyAlloc::new();
        let a = layout(dock(&[1]), vec![apps_page(&mut k, 2, 1)]);
        let b = layout(vec![], vec![page(&mut k, vec![icon(1), icon(2)])]);
        assert_ne!(fingerprint(&canon(&a)), fingerprint(&canon(&b)));
    }

    #[test]
    fn folder_key_uses_name_and_members_not_the_folder_key() {
        let mut k = KeyAlloc::new();
        let f = folder(&mut k, &[&[1, 2], &[3]]);
        let l = layout(vec![], vec![page(&mut k, vec![Tile::Folder(f)])]);
        let c = canon(&l);
        match &c.pages()[0][0] {
            CanonKey::Folder { name, pages } => {
                assert_eq!(name.as_str(), "Folder");
                assert_eq!(pages.len(), 2);
                assert_eq!(pages[0].len(), 2);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn widget_key_ignores_selection_and_keeps_size() {
        let mut k = KeyAlloc::new();
        let l = layout(
            vec![],
            vec![page(&mut k, vec![wid(WidgetSize::Medium, 7), icon(1)])],
        );
        match &canon(&l).pages()[0][0] {
            CanonKey::Widget { id: i, size, .. } => {
                assert_eq!(i.as_str(), "com.example.app7");
                assert_eq!(*size, WidgetSize::Medium);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            id(7),
            ItemId::Display(DisplayId::parse("com.example.app7").unwrap())
        );
    }

    #[test]
    fn pinned_page_lists_tiles_in_screen_order() {
        let mut k = KeyAlloc::new();
        // Tile list: app1, app2, app3. Pin app1 at cell 5: it sits after app2 and app3 on screen.
        let tiles = vec![icon(1), icon(2), icon(3)];
        let pinned = Arc::new(Page::new(
            k.page().unwrap(),
            tiles.clone(),
            Pins::new(vec![(id(1), crate::id::Cell::new(5).unwrap())]),
        ));
        let l = layout(vec![], vec![pinned]);
        let ids: Vec<ItemId> = canon(&l).pages()[0]
            .iter()
            .map(|key| match key {
                CanonKey::Other { id, .. } => id.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(ids, vec![id(2), id(3), id(1)]);
    }

    #[test]
    fn fingerprint_hex_is_64_digits() {
        let mut k = KeyAlloc::new();
        let l = layout(vec![], vec![apps_page(&mut k, 1, 1)]);
        let f = fingerprint(&canon(&l));
        assert_eq!(f.to_hex().len(), 64);
        assert_eq!(f.short(), f.to_hex()[..8]);
        assert_eq!(f.to_string(), f.to_hex());
    }

    #[test]
    fn fingerprint_of_empty_layout_is_stable() {
        let l = layout(vec![], vec![]);
        // Frozen: a change here changes every stored plan hash and backup id.
        assert_eq!(
            fingerprint(&canon(&l)).to_hex(),
            "f0d278eacbee4eeac1f3cc75d5efda8dc5dff129bed3da9ad3b0e11fc64ae910"
        );
    }
}
