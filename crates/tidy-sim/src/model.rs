//! `SbState`: the sim's own model of SpringBoard. No type here comes from `tidy-core`.

use std::collections::{BTreeMap, BTreeSet};

use plist::Dictionary;

/// The fixed fake UDID of the Demo phone and of every synthetic fixture (P40).
pub const FAKE_UDID: &str = "00000000-0000000000000000";

/// Grid limits the phone reports through `getHomeScreenIconMetrics`. Built with `Grid::new`, which refuses
/// a grid the cell arithmetic cannot hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    cols: u8,
    rows: u8,
    dock: u8,
    folder_cols: u8,
    folder_rows: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridError {
    /// A page or folder dimension is zero.
    Empty,
    /// More page cells than a `u8` cell index can name.
    TooManyCells(u16),
}

impl Default for Grid {
    fn default() -> Self {
        // Spec section 4: 4 x 6 page, dock of 4, folder page of 9 (HM; unverified, OQ10).
        Self {
            cols: 4,
            rows: 6,
            dock: 4,
            folder_cols: 3,
            folder_rows: 3,
        }
    }
}

impl Grid {
    /// Cells are `u8` indexes, so a page holds at most 256 of them.
    pub const MAX_CELLS: u16 = 256;

    pub fn new(
        cols: u8,
        rows: u8,
        dock: u8,
        folder_cols: u8,
        folder_rows: u8,
    ) -> Result<Self, GridError> {
        if cols == 0 || rows == 0 || folder_cols == 0 || folder_rows == 0 {
            return Err(GridError::Empty);
        }
        let cells = u16::from(cols) * u16::from(rows);
        if cells > Self::MAX_CELLS {
            return Err(GridError::TooManyCells(cells));
        }
        Ok(Self {
            cols,
            rows,
            dock,
            folder_cols,
            folder_rows,
        })
    }

    pub fn cols(&self) -> u8 {
        self.cols
    }

    pub fn rows(&self) -> u8 {
        self.rows
    }

    pub fn dock(&self) -> u8 {
        self.dock
    }

    pub fn folder_cols(&self) -> u8 {
        self.folder_cols
    }

    pub fn folder_rows(&self) -> u8 {
        self.folder_rows
    }

    pub fn cells(&self) -> usize {
        usize::from(self.cols) * usize::from(self.rows)
    }

    /// True if an empty page has room for `f`.
    pub fn holds(&self, f: Footprint) -> bool {
        f.w <= self.cols && f.h <= self.rows
    }

    pub fn folder_cells(&self) -> usize {
        usize::from(self.folder_cols) * usize::from(self.folder_rows)
    }
}

/// `ApplicationType` as Installation Proxy reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppKind {
    User,
    System,
    /// Any other type string. It never counts as Home Screen eligible.
    Other(String),
}

impl AppKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::User => "User",
            Self::System => "System",
            Self::Other(s) => s,
        }
    }

    pub fn is_home_eligible(&self) -> bool {
        matches!(self, Self::User | Self::System)
    }
}

/// One installed app (or placeholder).
// Each flag is a separate Installation Proxy attribute.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub bundle: String,
    pub name: String,
    pub kind: AppKind,
    /// `SBAppTags` contains `hidden`. SpringBoard does not show the app on its own; a write that leaves it
    /// out of `ignored` is covered by `Quirks::hidden_apps_need_ignored`.
    pub hidden: bool,
    /// `IsDemotedApp`: the binary is gone, the icon stays.
    pub offloaded: bool,
    /// `IsPlaceholder`: still downloading.
    pub placeholder: bool,
    /// A hidden helper that SpringBoard drops from any page (P11).
    pub helper: bool,
}

impl App {
    pub fn user(bundle: &str, name: &str) -> Self {
        Self::new(bundle, name, AppKind::User)
    }

    pub fn system(bundle: &str, name: &str) -> Self {
        Self::new(bundle, name, AppKind::System)
    }

    fn new(bundle: &str, name: &str, kind: AppKind) -> Self {
        Self {
            bundle: bundle.to_owned(),
            name: name.to_owned(),
            kind,
            hidden: false,
            offloaded: false,
            placeholder: false,
            helper: false,
        }
    }

    #[must_use]
    pub fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    #[must_use]
    pub fn helper(mut self) -> Self {
        self.hidden = true;
        self.helper = true;
        self
    }

    #[must_use]
    pub fn offloaded(mut self) -> Self {
        self.offloaded = true;
        self
    }

    #[must_use]
    pub fn placeholder(mut self) -> Self {
        self.placeholder = true;
        self
    }

    /// Installation Proxy lists placeholders and offloaded apps only with `ShowPlaceholders`.
    pub fn is_placeholder_like(&self) -> bool {
        self.placeholder || self.offloaded
    }

    /// The App Library lists this app when it is on no page: Home Screen eligible and not hidden.
    pub fn is_re_addable(&self) -> bool {
        self.kind.is_home_eligible() && !self.hidden
    }
}

/// The widget footprint in cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Footprint {
    pub w: u8,
    pub h: u8,
}

impl Footprint {
    pub const ONE: Self = Self { w: 1, h: 1 };

    /// `gridSize` to cells: small 2x2, medium 4x2, large 4x4, extraLarge 4x4 (spec section 4). An unknown
    /// size is treated as small.
    pub fn from_grid_size(size: Option<&str>) -> Self {
        match size {
            Some("medium") => Self { w: 4, h: 2 },
            Some("large" | "extraLarge") => Self { w: 4, h: 4 },
            _ => Self { w: 2, h: 2 },
        }
    }
}

/// Widget-like data of an icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Widget {
    pub footprint: Footprint,
    /// A stack has an `elements` list.
    pub stack: bool,
    /// A single configured widget: the id of its settings. A read exports it only as
    /// `userSelectedElementIdentifier`.
    pub uid: Option<String>,
    /// A stack: the element on show.
    pub chosen: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum IconKind {
    App,
    /// Icon of an offloaded app: `displayIdentifier` only.
    Offloaded,
    WebClip,
    /// A Safari web app or other "extra icon": `bundleIdentifier` differs from `displayIdentifier`.
    WebApp,
    /// Single widget, stack or `appPredictions`.
    Widget(Widget),
    /// Folder pages. The folder's own keys (`displayName`, `defaultDisplayName`) stay in `raw`.
    Folder(Vec<Vec<Icon>>),
}

/// What the sim matches an icon by when it lays out a page: a pin, a kept cell, an old page.
///
/// An item and a folder are different kinds, so no string makes one match the other. A folder has
/// no id on the device (P35): its key is the content-derived id the sim makes for it, and an id
/// that comes from the wire (a `fixedLocations` key) names an item only. Without the kind, an app
/// whose id spells a folder's key took the folder's pin.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IconKey {
    Item(String),
    Folder(String),
}

/// One icon as SpringBoard stores it.
#[derive(Clone, Debug, PartialEq)]
pub struct Icon {
    /// `displayIdentifier`, else `bundleIdentifier`.
    pub id: String,
    pub kind: IconKind,
    /// The dictionary SpringBoard keeps: unknown keys survive. Keys the sim derives (`iconLists` of a
    /// folder, `uniqueIdentifier` and `userSelectedElementIdentifier` of a widget) are not stored here.
    pub raw: Dictionary,
}

impl Icon {
    pub fn footprint(&self) -> Footprint {
        match &self.kind {
            IconKind::Widget(w) => w.footprint,
            _ => Footprint::ONE,
        }
    }

    pub fn is_widget(&self) -> bool {
        matches!(self.kind, IconKind::Widget(_))
    }

    pub fn is_folder(&self) -> bool {
        matches!(self.kind, IconKind::Folder(_))
    }

    /// The key a page layout matches this icon by (see [`IconKey`]).
    pub fn key(&self) -> IconKey {
        if self.is_folder() {
            IconKey::Folder(self.id.clone())
        } else {
            IconKey::Item(self.id.clone())
        }
    }

    /// App-like ids that count as "on screen" for `ignored` purposes: apps and offloaded icons.
    pub fn is_app_like(&self) -> bool {
        matches!(self.kind, IconKind::App | IconKind::Offloaded)
    }

    pub fn is_web(&self) -> bool {
        matches!(self.kind, IconKind::WebClip | IconKind::WebApp)
    }

    /// An app icon built the way a client builds a new one: both keys, nothing else.
    pub fn app(bundle: &str) -> Self {
        let mut raw = Dictionary::new();
        raw.insert("bundleIdentifier".into(), bundle.into());
        raw.insert("displayIdentifier".into(), bundle.into());
        Self {
            id: bundle.to_owned(),
            kind: IconKind::App,
            raw,
        }
    }
}

/// An icon with its cell on a page.
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    pub cell: u8,
    pub icon: Icon,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    /// Uppercase UUID. A read never shows it (spec section 2.1).
    pub id: String,
    /// Sorted by cell. Gaps are real here and invisible in a read.
    pub slots: Vec<Slot>,
    /// `fixedLocations`: icon id to cell. A pin keeps its icon at that cell on the next write.
    pub pins: BTreeMap<String, u8>,
    /// Hidden pages read as normal pages (P20).
    pub hidden: bool,
}

impl Page {
    /// Item ids in screen order.
    pub fn ids(&self) -> Vec<&str> {
        self.slots.iter().map(|s| s.icon.id.as_str()).collect()
    }

    /// Icon keys in screen order.
    pub fn keys(&self) -> Vec<IconKey> {
        self.slots.iter().map(|s| s.icon.key()).collect()
    }

    pub fn cells(&self) -> Vec<u8> {
        self.slots.iter().map(|s| s.cell).collect()
    }

    /// True if some cell below the last used cell is free (a gap). `cols` is the grid width.
    pub fn has_gap(&self, cols: u8) -> bool {
        let cols = usize::from(cols);
        let mut used = BTreeSet::new();
        let mut last = 0;
        for s in &self.slots {
            let f = s.icon.footprint();
            let cell = usize::from(s.cell);
            for dy in 0..usize::from(f.h) {
                for dx in 0..usize::from(f.w) {
                    used.insert(cell + dy * cols + dx);
                }
            }
            last = last.max(cell);
        }
        (0..=last).any(|c| !used.contains(&c))
    }
}

/// Where an icon sits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Where {
    Dock(usize),
    Page { page: usize, cell: u8 },
    Folder { folder: String, page: usize },
}

/// SpringBoard's whole icon state plus the phone facts the sim needs.
#[derive(Clone, Debug, PartialEq)]
pub struct SbState {
    pub udid: String,
    pub device_name: String,
    pub model: String,
    pub ios_version: String,
    pub grid: Grid,
    pub dock: Vec<Icon>,
    pub pages: Vec<Page>,
    /// Installed apps and placeholders by bundle id.
    pub apps: BTreeMap<String, App>,
    /// Every web clip and web app the phone knows, on screen or not. A write cannot create or remove one
    /// (P10); this registry lets the sim put an omitted one back.
    pub web_items: BTreeMap<String, Dictionary>,
    /// Web clips that exist on the phone but that no read has shown yet (P25). A write puts them on a page
    /// when `stray_webclip_after_write` is on.
    pub unreported_web: Vec<Dictionary>,
    /// Counter for fresh page ids and widget ids. Deterministic.
    pub next_id: u64,
}

impl SbState {
    /// An empty phone: no apps, empty dock, no pages.
    pub fn empty() -> Self {
        Self {
            udid: FAKE_UDID.to_owned(),
            device_name: "Demo iPhone".to_owned(),
            model: "iPhone-Sim1,1".to_owned(),
            ios_version: "27.2".to_owned(),
            grid: Grid::default(),
            dock: Vec::new(),
            pages: Vec::new(),
            apps: BTreeMap::new(),
            web_items: BTreeMap::new(),
            unreported_web: Vec::new(),
            next_id: 1,
        }
    }

    pub fn install(&mut self, app: App) {
        self.apps.insert(app.bundle.clone(), app);
    }

    pub fn uninstall(&mut self, bundle: &str) {
        self.apps.remove(bundle);
    }

    /// A fresh deterministic uppercase UUID-shaped id.
    pub fn fresh_uuid(&mut self) -> String {
        let n = self.next_id;
        self.next_id += 1;
        format!("00000000-0000-4000-8000-{n:012X}")
    }

    /// Every icon of the dock, pages and folders, depth first.
    pub fn all_icons(&self) -> Vec<&Icon> {
        fn walk<'a>(icon: &'a Icon, out: &mut Vec<&'a Icon>) {
            out.push(icon);
            if let IconKind::Folder(pages) = &icon.kind {
                for child in pages.iter().flatten() {
                    walk(child, out);
                }
            }
        }
        let mut out = Vec::new();
        for icon in &self.dock {
            walk(icon, &mut out);
        }
        for page in &self.pages {
            for slot in &page.slots {
                walk(&slot.icon, &mut out);
            }
        }
        out
    }

    /// Ids of every icon on screen (apps, web clips, widgets; folders have no id and add none).
    pub fn placed_ids(&self) -> BTreeSet<String> {
        self.all_icons()
            .into_iter()
            .filter(|i| !i.is_folder())
            .map(|i| i.id.clone())
            .collect()
    }

    /// Ids of apps (and offloaded icons) on screen. This is the set `ignored` must not overlap.
    pub fn placed_app_ids(&self) -> BTreeSet<String> {
        self.all_icons()
            .into_iter()
            .filter(|i| i.is_app_like())
            .map(|i| i.id.clone())
            .collect()
    }

    /// The App Library: Home Screen eligible apps (hidden ones excluded) and web items that are not on a
    /// page. Derived, so it cannot drift from the pages.
    pub fn library(&self) -> BTreeSet<String> {
        let placed = self.placed_ids();
        let mut out: BTreeSet<String> = self
            .apps
            .values()
            .filter(|a| a.is_re_addable() && !placed.contains(&a.bundle))
            .map(|a| a.bundle.clone())
            .collect();
        out.extend(
            self.web_items
                .keys()
                .filter(|id| !placed.contains(*id))
                .cloned(),
        );
        out
    }

    pub fn locate(&self, id: &str) -> Option<Where> {
        for (i, icon) in self.dock.iter().enumerate() {
            if icon.id == id {
                return Some(Where::Dock(i));
            }
            if let Some(w) = locate_in_folder(icon, id) {
                return Some(w);
            }
        }
        for (p, page) in self.pages.iter().enumerate() {
            for slot in &page.slots {
                if slot.icon.id == id {
                    return Some(Where::Page {
                        page: p,
                        cell: slot.cell,
                    });
                }
                if let Some(w) = locate_in_folder(&slot.icon, id) {
                    return Some(w);
                }
            }
        }
        None
    }

    /// Item ids per page in screen order.
    pub fn page_ids(&self) -> Vec<Vec<String>> {
        self.pages
            .iter()
            .map(|p| p.slots.iter().map(|s| s.icon.id.clone()).collect())
            .collect()
    }
}

fn locate_in_folder(icon: &Icon, id: &str) -> Option<Where> {
    if let IconKind::Folder(pages) = &icon.kind {
        for (n, page) in pages.iter().enumerate() {
            if page.iter().any(|c| c.id == id) {
                let name = icon
                    .raw
                    .get("displayName")
                    .and_then(plist::Value::as_string)
                    .unwrap_or_default()
                    .to_owned();
                return Some(Where::Folder {
                    folder: name,
                    page: n,
                });
            }
        }
    }
    None
}
