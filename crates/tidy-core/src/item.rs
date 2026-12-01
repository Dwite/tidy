//! Typed layer (O§2.3): what the editor edits.
//!
//! Classification follows spec §3.1, with the P37 and P38 fixes. Container rules live in the
//! types: a [`DockTile`] has no widget, a [`FolderPage`] holds only [`Icon`] values and is never
//! empty. Decode is lenient, so a device item that breaks those rules is kept as an
//! [`IconKind::Unknown`] icon and the page holding it is locked (see `decode`).

use std::fmt;
use std::sync::Arc;

use plist::Value;

use crate::id::{AnonId, BundleId, DisplayId, FolderKey, ItemId};
use crate::nonempty::NonEmptyVec;
use crate::raw::{KeyDebug, RawDict};

/// Footprint of a multi-cell item, in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shape {
    S1x1,
    W2x2,
    W4x2,
    W4x4,
}

impl Shape {
    /// All shapes, in `index` order.
    pub const ALL: [Shape; 4] = [Shape::S1x1, Shape::W2x2, Shape::W4x2, Shape::W4x4];

    /// Position in [`Shape::ALL`]. Row of the footprint table.
    pub const fn index(self) -> usize {
        match self {
            Shape::S1x1 => 0,
            Shape::W2x2 => 1,
            Shape::W4x2 => 2,
            Shape::W4x4 => 3,
        }
    }

    /// Width and height in cells.
    pub const fn size(self) -> (u8, u8) {
        match self {
            Shape::S1x1 => (1, 1),
            Shape::W2x2 => (2, 2),
            Shape::W4x2 => (4, 2),
            Shape::W4x4 => (4, 4),
        }
    }

    pub const fn cells(self) -> u8 {
        let (w, h) = self.size();
        w * h
    }
}

/// `gridSize` of a widget (spec §3.6, §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WidgetSize {
    Small,
    Medium,
    Large,
    ExtraLarge,
}

impl WidgetSize {
    /// Parse the `gridSize` string. Unknown strings are `None` (IS raises an error here).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "small" => Some(Self::Small),
            "medium" => Some(Self::Medium),
            "large" => Some(Self::Large),
            "extraLarge" => Some(Self::ExtraLarge),
            _ => None,
        }
    }

    /// Small is 2x2, medium 4x2, large and extra large 4x4 (spec §4).
    pub fn shape(self) -> Shape {
        match self {
            Self::Small => Shape::W2x2,
            Self::Medium => Shape::W4x2,
            Self::Large | Self::ExtraLarge => Shape::W4x4,
        }
    }
}

/// What kind of leaf an [`Icon`] is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IconKind {
    /// `displayIdentifier == bundleIdentifier`, or only `bundleIdentifier`.
    App { bundle: BundleId },
    /// Only `displayIdentifier`, no `bundleIdentifier` (P9, C8). Classified by shape, not cause.
    Offloaded,
    /// Has `webClipURL` (P10).
    WebClip,
    /// `bundleIdentifier != displayIdentifier`. `owner == com.apple.mobilesafari` is a Safari web
    /// app (P8). Any other owner is an extra icon of an installed app.
    WebApp { owner: BundleId },
    /// 1x1, unrecognised shape, movable, never edited.
    Unknown,
}

/// A 1x1 leaf item.
#[derive(Clone, Debug, PartialEq)]
pub struct Icon {
    pub(crate) id: ItemId,
    pub(crate) kind: IconKind,
    pub(crate) raw: RawDict,
}

impl Icon {
    pub fn id(&self) -> &ItemId {
        &self.id
    }

    pub fn kind(&self) -> &IconKind {
        &self.kind
    }

    /// The item as the phone sent it. Written back unchanged (P6).
    pub fn raw(&self) -> &RawDict {
        &self.raw
    }

    /// Apps, offloaded apps and web clips can be pinned (spec §6).
    pub fn is_pinnable(&self) -> bool {
        matches!(
            self.kind,
            IconKind::App { .. } | IconKind::Offloaded | IconKind::WebClip
        )
    }

    /// Apps and offloaded apps can go to the App Library and come back. Web clips and web apps
    /// must stay on screen (P10, C2), and an unknown item is never edited.
    pub fn is_library_app(&self) -> bool {
        matches!(self.kind, IconKind::App { .. } | IconKind::Offloaded)
    }
}

/// One element of a widget stack and of a single widget's body.
#[derive(Clone, Debug, PartialEq)]
pub enum WidgetBody {
    /// A single widget. `unique` is usually absent in a read (P12).
    /// `selected` is `userSelectedElementIdentifier` (P26).
    Single {
        unique: Option<Arc<str>>,
        selected: Option<Arc<str>>,
    },
    /// A Smart Stack. `selected` is the visible element, not an id alias (P13, P14).
    Stack {
        elements: Arc<[RawDict]>,
        selected: Option<Arc<str>>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Widget {
    pub(crate) id: ItemId,
    pub(crate) display: DisplayId,
    pub(crate) size: WidgetSize,
    pub(crate) body: WidgetBody,
    pub(crate) raw: RawDict,
}

impl Widget {
    pub fn id(&self) -> &ItemId {
        &self.id
    }

    /// `displayIdentifier`. Two widgets of one extension differ only here (P7).
    pub fn display(&self) -> &DisplayId {
        &self.display
    }

    pub fn size(&self) -> WidgetSize {
        self.size
    }

    pub fn body(&self) -> &WidgetBody {
        &self.body
    }

    pub fn raw(&self) -> &RawDict {
        &self.raw
    }
}

/// A widget-like item we cannot model: `elementType` set to something other than `widget`
/// (P37), an unknown `gridSize`, or a malformed body. Kept verbatim.
#[derive(Clone, Debug, PartialEq)]
pub struct Opaque {
    pub(crate) id: ItemId,
    /// `None` when we cannot size it. A page holding such an item is locked.
    pub(crate) footprint: Option<Shape>,
    pub(crate) raw: RawDict,
}

impl Opaque {
    pub fn id(&self) -> &ItemId {
        &self.id
    }

    pub fn footprint(&self) -> Option<Shape> {
        self.footprint
    }

    pub fn raw(&self) -> &RawDict {
        &self.raw
    }
}

/// A folder name (P36). `Debug` shows the length of a name, never the name (G17).
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum FolderName {
    /// No `displayName` key. `default_display_name` is a copy of `defaultDisplayName` for
    /// display. The folder's `rest` dictionary stays the source of truth for output.
    Default {
        default_display_name: Option<Arc<str>>,
    },
    /// `displayName` present, possibly the empty string.
    Custom(Arc<str>),
}

impl fmt::Debug for FolderName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default {
                default_display_name,
            } => match default_display_name {
                Some(n) => write!(f, "Default(<{} bytes>)", n.len()),
                None => f.write_str("Default(None)"),
            },
            Self::Custom(n) => write!(f, "Custom(<{} bytes>)", n.len()),
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct Folder {
    pub(crate) key: FolderKey,
    pub(crate) name: FolderName,
    pub(crate) pages: Vec<FolderPage>,
    /// The folder dictionary minus `iconLists`, `listType`, an `iconType` of `"folder"` (P5) and a
    /// string `displayName`.
    pub(crate) rest: RawDict,
    /// All keys of the folder dictionary in the read's order, so an encoder can put
    /// `iconLists`, `displayName` and `listType` back where they were.
    pub(crate) key_order: Arc<[String]>,
}

impl fmt::Debug for Folder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Folder")
            .field("key", &self.key)
            .field("name", &self.name)
            .field("pages", &self.pages)
            .field("rest", &self.rest)
            .field(
                "key_order",
                &self
                    .key_order
                    .iter()
                    .map(|k| KeyDebug(k))
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Folder {
    pub fn key(&self) -> FolderKey {
        self.key
    }

    pub fn id(&self) -> ItemId {
        ItemId::Folder(self.key)
    }

    pub fn name(&self) -> &FolderName {
        &self.name
    }

    pub fn pages(&self) -> &[FolderPage] {
        &self.pages
    }

    pub fn rest(&self) -> &RawDict {
        &self.rest
    }

    pub fn key_order(&self) -> &[String] {
        &self.key_order
    }

    /// All icons in all folder pages, in order.
    pub fn icons(&self) -> impl Iterator<Item = &Icon> {
        self.pages.iter().flat_map(FolderPage::icons)
    }
}

impl Folder {
    /// A folder made by an edit. It has no device dictionary, so `rest` is empty and the key order
    /// is the one SpringBoard itself writes for a new folder.
    pub(crate) fn created(key: FolderKey, name: &str, first: Icon, second: Icon) -> Self {
        let page = NonEmptyVec::new(vec![first, second]).map(FolderPage);
        let (rest, key_order) = Self::created_parts();
        Self {
            key,
            name: FolderName::Custom(Arc::from(name)),
            pages: page.into_iter().collect(),
            rest,
            key_order,
        }
    }

    /// `rest` and `key_order` of a folder made by an edit. `replay` makes a folder the same way.
    pub(crate) fn created_parts() -> (RawDict, Arc<[String]>) {
        (
            RawDict::new(plist::Dictionary::new()),
            Arc::from(vec![
                "displayName".to_owned(),
                "iconLists".to_owned(),
                "listType".to_owned(),
            ]),
        )
    }
}

/// One page inside a folder. Never empty, holds only 1x1 icons (spec §3.8).
#[derive(Clone, Debug, PartialEq)]
pub struct FolderPage(pub(crate) NonEmptyVec<Icon>);

impl FolderPage {
    pub fn icons(&self) -> std::slice::Iter<'_, Icon> {
        self.0.iter()
    }

    pub(crate) fn icons_mut(&mut self) -> std::slice::IterMut<'_, Icon> {
        self.0.iter_mut()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Always `false`.
    pub fn is_empty(&self) -> bool {
        false
    }
}

/// A tile on a Home Screen page. Widgets and unknown multi-cell items live only here.
#[derive(Clone, Debug, PartialEq)]
pub enum Tile {
    Icon(Icon),
    Folder(Folder),
    Widget(Widget),
    Opaque(Opaque),
}

impl Tile {
    pub fn id(&self) -> ItemId {
        match self {
            Tile::Icon(i) => i.id.clone(),
            Tile::Folder(f) => f.id(),
            Tile::Widget(w) => w.id.clone(),
            Tile::Opaque(o) => o.id.clone(),
        }
    }

    /// Footprint of the tile, or `None` for an [`Opaque`] we cannot size.
    pub fn shape(&self) -> Option<Shape> {
        match self {
            Tile::Icon(_) | Tile::Folder(_) => Some(Shape::S1x1),
            Tile::Widget(w) => Some(w.size.shape()),
            Tile::Opaque(o) => o.footprint,
        }
    }

    /// Cells the tile covers, or `None` for an [`Opaque`] we cannot size.
    pub fn cells(&self) -> Option<u8> {
        self.shape().map(Shape::cells)
    }

    /// Only apps, offloaded apps and web clips can hold a pinned cell (spec §6).
    pub fn is_pinnable(&self) -> bool {
        matches!(self, Tile::Icon(i) if i.is_pinnable())
    }
}

/// A dock tile. No widgets (spec §3.9). Folders are allowed `[inf]` (OQ10).
#[derive(Clone, Debug, PartialEq)]
pub enum DockTile {
    Icon(Icon),
    Folder(Folder),
}

impl DockTile {
    pub fn id(&self) -> ItemId {
        match self {
            DockTile::Icon(i) => i.id.clone(),
            DockTile::Folder(f) => f.id(),
        }
    }

    pub fn into_tile(self) -> Tile {
        match self {
            DockTile::Icon(i) => Tile::Icon(i),
            DockTile::Folder(f) => Tile::Folder(f),
        }
    }
}

impl Tile {
    /// The tile as a dock tile. Widgets and opaque items cannot go in the dock, so they come back
    /// as `Err`.
    pub fn into_dock(self) -> Result<DockTile, Tile> {
        match self {
            Tile::Icon(i) => Ok(DockTile::Icon(i)),
            Tile::Folder(f) => Ok(DockTile::Folder(f)),
            other @ (Tile::Widget(_) | Tile::Opaque(_)) => Err(other),
        }
    }
}

/// The keys SpringBoard rewrites on a widget-like item. It keeps a single widget's settings id
/// and a stack's chosen element apart from the item and gives them back as
/// `userSelectedElementIdentifier` only (P12), or not at all (P14). Core expects the rewrite on a
/// widget it models ([`Widget`]); an item it cannot model ([`Opaque`]) must come back as read, so
/// one that carries any of these keys is refused (K6, `KeepRule::OpaqueRewritten`). The list is
/// the fake SpringBoard's (`tidy-sim` `apply.rs`, `parse_widget`); a test checks that the sim
/// rewrites no other key.
pub const WIDGET_KEYS_REWRITTEN: [&str; 2] = ["uniqueIdentifier", "userSelectedElementIdentifier"];

/// True if core cannot model `d` (see [`Opaque`]) and the phone rewrites one of its keys
/// ([`WIDGET_KEYS_REWRITTEN`]).
pub(crate) fn opaque_and_rewritten(d: &plist::Dictionary) -> bool {
    WIDGET_KEYS_REWRITTEN.iter().any(|k| d.contains_key(k))
        && matches!(classify(&RawDict::new(d.clone())), Class::Opaque { .. })
}

/// How an item dictionary classifies (spec §3.1). No ids yet, no recursion into folders.
#[derive(Debug)]
pub(crate) enum Class {
    Folder,
    Widget {
        display: DisplayId,
        size: WidgetSize,
        body: WidgetBody,
    },
    Opaque {
        footprint: Option<Shape>,
    },
    Icon(IconKind),
}

fn is_str(raw: &RawDict, key: &str, want: &str) -> bool {
    matches!(raw.get(key), Some(Value::String(s)) if s == want)
}

fn arc_str(raw: &RawDict, key: &str) -> Option<Arc<str>> {
    raw.get_str(key).map(Arc::from)
}

/// The `elements` of a widget item.
enum Elements {
    /// No `elements` key: a single widget.
    Absent,
    /// An array of dictionaries: a stack.
    Stack(Arc<[RawDict]>),
    /// Present, but not an array of dictionaries.
    Malformed,
}

fn elements(raw: &RawDict) -> Elements {
    match raw.get("elements") {
        None => Elements::Absent,
        Some(Value::Array(a)) => {
            let dicts: Option<Vec<RawDict>> = a
                .iter()
                .map(|v| v.as_dictionary().map(|d| RawDict::new(d.clone())))
                .collect();
            dicts.map_or(Elements::Malformed, |v| Elements::Stack(Arc::from(v)))
        }
        Some(_) => Elements::Malformed,
    }
}

/// Classify one item dictionary, in IS order (spec §3.1) with P37 and P38.
///
/// `iconLists` alone never makes a folder (P38): widgets carry an empty one.
pub(crate) fn classify(raw: &RawDict) -> Class {
    // 1. Folder: `listType == "folder"` or the old `iconType == "folder"` (P5).
    if is_str(raw, "listType", "folder") || is_str(raw, "iconType", "folder") {
        return Class::Folder;
    }

    let size = raw.get_str("gridSize").and_then(WidgetSize::parse);
    let footprint = size.map(WidgetSize::shape);
    let element_type = raw.get("elementType");

    // 2a. `elementType` set to anything but "widget" (for example `appPredictions`): opaque (P37).
    if matches!(element_type, Some(v) if !matches!(v, Value::String(s) if s == "widget")) {
        return Class::Opaque { footprint };
    }

    // 2b. Widget or stack: `elementType == "widget"` or `iconType == "custom"`.
    if element_type.is_some() || is_str(raw, "iconType", "custom") {
        let parsed = (|| {
            let display = DisplayId::parse(raw.get_str("displayIdentifier")?).ok()?;
            let body = match elements(raw) {
                Elements::Stack(elements) => WidgetBody::Stack {
                    elements,
                    selected: arc_str(raw, "userSelectedElementIdentifier"),
                },
                Elements::Absent => WidgetBody::Single {
                    unique: arc_str(raw, "uniqueIdentifier"),
                    selected: arc_str(raw, "userSelectedElementIdentifier"),
                },
                Elements::Malformed => return None,
            };
            Some((display, size?, body))
        })();
        return match parsed {
            Some((display, size, body)) => Class::Widget {
                display,
                size,
                body,
            },
            None => Class::Opaque { footprint },
        };
    }

    // 2c. Other widget-like signals from UJ: `iconType == "widget"`, a `gridSize`, `elements`.
    // Any of them on an item that is not a recognised widget means "do not size as 1 cell" (P37).
    if is_str(raw, "iconType", "widget")
        || raw.get("gridSize").is_some()
        || raw.get("elements").is_some()
    {
        return Class::Opaque { footprint };
    }

    // 3. Web clip.
    if raw.get("webClipURL").is_some() {
        return Class::Icon(IconKind::WebClip);
    }

    // 4./5. Web app, app, offloaded app.
    let bundle = raw
        .get_str("bundleIdentifier")
        .and_then(|s| BundleId::parse(s).ok());
    let display = raw.get_str("displayIdentifier");
    Class::Icon(match (bundle, display) {
        (Some(b), Some(d)) if b.as_str() != d => IconKind::WebApp { owner: b },
        (Some(b), _) => IconKind::App { bundle: b },
        (None, Some(_)) => IconKind::Offloaded,
        (None, None) => IconKind::Unknown,
    })
}

/// The footprint of a raw item dictionary and whether it is widget-like, as [`classify`] and
/// [`Tile::shape`] see it, without copying the dictionary: a folder and an icon are 1x1; an item
/// with a widget signal (`elementType`, `iconType` `custom` or `widget`, `gridSize`, `elements`)
/// takes the size of its `gridSize`, `None` when that is missing or unknown.
pub(crate) fn raw_footing(d: &plist::Dictionary) -> (Option<Shape>, bool) {
    let is = |k: &str, want: &str| matches!(d.get(k), Some(Value::String(s)) if s == want);
    if is("listType", "folder") || is("iconType", "folder") {
        return (Some(Shape::S1x1), false);
    }
    let widget = d.contains_key("elementType")
        || is("iconType", "custom")
        || is("iconType", "widget")
        || d.contains_key("gridSize")
        || d.contains_key("elements");
    if !widget {
        return (Some(Shape::S1x1), false);
    }
    let size = d
        .get("gridSize")
        .and_then(Value::as_string)
        .and_then(WidgetSize::parse);
    (size.map(WidgetSize::shape), true)
}

/// Id string of an icon: `displayIdentifier`, else `bundleIdentifier` (P7).
pub(crate) fn icon_display_id(raw: &RawDict) -> Option<DisplayId> {
    raw.get_str("displayIdentifier")
        .or_else(|| raw.get_str("bundleIdentifier"))
        .and_then(|s| DisplayId::parse(s).ok())
}

/// Id string of a widget-like item: `displayIdentifier` only. `bundleIdentifier` is the
/// extension id and is shared by several widgets (P7).
pub(crate) fn widget_display_id(raw: &RawDict) -> Option<DisplayId> {
    raw.get_str("displayIdentifier")
        .and_then(|s| DisplayId::parse(s).ok())
}

/// The id of an item with no usable display id. Occurrence 0. Decode fixes the occurrence.
pub(crate) fn anon_id(raw: &RawDict) -> ItemId {
    ItemId::Anon(AnonId::from_hash(anon_hash(raw), 0))
}

/// The content hash an anonymous id comes from. It leaves out the field the phone rewrites on
/// its own at any depth ([`volatile`](crate::raw::volatile)), so such a rewrite keeps the id.
pub(crate) fn anon_hash(raw: &RawDict) -> u128 {
    raw.content_hash()
}

#[cfg(test)]
mod tests {
    use super::*;
    use plist::Dictionary;

    fn dict(pairs: &[(&str, Value)]) -> RawDict {
        let mut d = Dictionary::new();
        for (k, v) in pairs {
            d.insert((*k).to_string(), v.clone());
        }
        RawDict::new(d)
    }

    fn s(v: &str) -> Value {
        Value::String(v.to_string())
    }

    #[test]
    fn folder_by_list_type_and_old_icon_type() {
        assert!(matches!(
            classify(&dict(&[("listType", s("folder"))])),
            Class::Folder
        ));
        assert!(matches!(
            classify(&dict(&[("iconType", s("folder"))])),
            Class::Folder
        ));
    }

    #[test]
    fn icon_lists_alone_is_not_a_folder() {
        let d = dict(&[
            ("bundleIdentifier", s("com.example.alpha")),
            ("displayIdentifier", s("com.example.alpha")),
            ("iconLists", Value::Array(vec![])),
        ]);
        assert!(matches!(classify(&d), Class::Icon(IconKind::App { .. })));
    }

    #[test]
    fn widget_with_unknown_grid_size_is_opaque_without_footprint() {
        let d = dict(&[
            ("elementType", s("widget")),
            ("iconType", s("custom")),
            (
                "displayIdentifier",
                s("00000000-0000-0000-0000-000000000001"),
            ),
            ("gridSize", s("huge")),
        ]);
        assert!(matches!(classify(&d), Class::Opaque { footprint: None }));
    }

    #[test]
    fn app_predictions_is_opaque_even_with_a_known_size() {
        let d = dict(&[
            ("elementType", s("appPredictions")),
            ("gridSize", s("medium")),
        ]);
        assert!(matches!(
            classify(&d),
            Class::Opaque {
                footprint: Some(Shape::W4x2)
            }
        ));
    }

    #[test]
    fn bare_grid_size_is_opaque_not_one_cell() {
        let d = dict(&[("displayIdentifier", s("x")), ("gridSize", s("small"))]);
        assert!(matches!(
            classify(&d),
            Class::Opaque {
                footprint: Some(Shape::W2x2)
            }
        ));
    }

    #[test]
    fn display_and_bundle_shapes() {
        let app = dict(&[
            ("bundleIdentifier", s("a.b")),
            ("displayIdentifier", s("a.b")),
        ]);
        assert!(matches!(classify(&app), Class::Icon(IconKind::App { .. })));
        let only_bundle = dict(&[("bundleIdentifier", s("a.b"))]);
        assert!(matches!(
            classify(&only_bundle),
            Class::Icon(IconKind::App { .. })
        ));
        let off = dict(&[("displayIdentifier", s("a.b"))]);
        assert!(matches!(classify(&off), Class::Icon(IconKind::Offloaded)));
        let web = dict(&[
            ("bundleIdentifier", s("a.b")),
            ("displayIdentifier", s("uuid")),
        ]);
        assert!(matches!(
            classify(&web),
            Class::Icon(IconKind::WebApp { .. })
        ));
        assert!(matches!(
            classify(&dict(&[])),
            Class::Icon(IconKind::Unknown)
        ));
    }

    #[test]
    fn non_string_ids_count_as_absent() {
        let d = dict(&[("displayIdentifier", Value::Boolean(true))]);
        assert!(matches!(classify(&d), Class::Icon(IconKind::Unknown)));
    }

    /// `raw_footing` and `classify` agree on every shape class.
    #[test]
    fn raw_footing_agrees_with_classify() {
        let cases = [
            dict(&[("listType", s("folder"))]),
            dict(&[("iconType", s("folder")), ("gridSize", s("large"))]),
            dict(&[("bundleIdentifier", s("a.b"))]),
            dict(&[
                ("elementType", s("appPredictions")),
                ("gridSize", s("medium")),
            ]),
            dict(&[("elementType", s("widget")), ("gridSize", s("huge"))]),
            dict(&[
                ("iconType", s("custom")),
                ("displayIdentifier", s("w")),
                ("gridSize", s("small")),
                ("elements", Value::Array(vec![])),
            ]),
            dict(&[("iconType", s("widget"))]),
            dict(&[("gridSize", s("extraLarge"))]),
            dict(&[("elements", s("x"))]),
            dict(&[("webClipURL", s("u")), ("displayIdentifier", s("c"))]),
        ];
        for raw in cases {
            let (shape, widget) = raw_footing(raw.as_dictionary());
            let (want, want_widget) = match classify(&raw) {
                Class::Folder | Class::Icon(_) => (Some(Shape::S1x1), false),
                Class::Widget { size, .. } => (Some(size.shape()), true),
                Class::Opaque { footprint } => (footprint, true),
            };
            assert_eq!((shape, widget), (want, want_widget), "{raw:?}");
        }
    }

    #[test]
    fn widget_cells() {
        assert_eq!(WidgetSize::Small.shape().cells(), 4);
        assert_eq!(WidgetSize::Medium.shape().cells(), 8);
        assert_eq!(WidgetSize::Large.shape().cells(), 16);
        assert_eq!(WidgetSize::ExtraLarge.shape().cells(), 16);
    }
}
