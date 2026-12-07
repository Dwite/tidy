//! The layout file: a Home Screen written down in TOML, and the edits that turn a phone's
//! layout into it.
//!
//! The format is documented in the crate docs ([`crate`]). [`LayoutFile::parse`] reads it,
//! [`export`] writes the layout of a read as a starting file, and [`plan`] edits a
//! [`Session`]'s draft until it is the layout the file names. The edits are the ordinary ones
//! of the core ([`Session::move_item`] and the rest), so every limit of a layout holds for a
//! draft built here, and the change list, the validation and the write that follow are the
//! engine's, unchanged.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use serde::Deserialize;
use tidy_core::{
    Cell, Container, DockTile, EditError, Folder, FolderKey, FolderName, ItemId, Layout, PageKey,
    Place, Session, Tile, shown,
};
use tidy_engine::tools::{ItemView, LayoutView};

/// The only format version this tidy reads.
pub const VERSION: u32 = 1;

/// The most bytes of a layout file. A phone holds a few hundred items.
pub const MAX_BYTES: u64 = 1 << 20;

/// What to do with an item that is on the phone but not in the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unlisted {
    /// Refuse the file and name the items. The default: a file that forgets an app is a mistake
    /// to catch, not a request to hide the app.
    #[default]
    Error,
    /// Take unlisted apps off the Home Screen. They stay in the App Library.
    Library,
    /// Leave unlisted items where they are, after the listed items of their page.
    KeepEnd,
}

/// One entry of a dock or a page: a string, `{ widget }`, or `{ folder, pages }`. A table with
/// any other key, or with the keys of both forms, is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// An item by its id, as `tidy read` prints it: a bundle id for an app.
    Id(String),
    /// A widget or a stack by its id. The same as the bare id; it marks the entry in the file.
    Widget { widget: String },
    /// A folder by its name, with the ids of its items, page by page.
    Folder {
        folder: String,
        pages: Vec<Vec<String>>,
    },
}

impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(EntryVisitor)
    }
}

struct EntryVisitor;

impl<'de> serde::de::Visitor<'de> for EntryVisitor {
    type Value = Entry;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "an item id, `{ widget = \"<id>\" }` or `{ folder = \"<name>\", pages = [[...]] }`",
        )
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Entry, E> {
        Ok(Entry::Id(v.to_owned()))
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Entry, A::Error> {
        use serde::de::Error;
        const KEYS: &[&str] = &["widget", "folder", "pages"];
        let (mut widget, mut folder, mut pages) = (None, None, None);
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "widget" if widget.is_some() => return Err(A::Error::duplicate_field("widget")),
                "folder" if folder.is_some() => return Err(A::Error::duplicate_field("folder")),
                "pages" if pages.is_some() => return Err(A::Error::duplicate_field("pages")),
                "widget" => widget = Some(map.next_value::<String>()?),
                "folder" => folder = Some(map.next_value::<String>()?),
                "pages" => pages = Some(map.next_value::<Vec<Vec<String>>>()?),
                other => return Err(A::Error::unknown_field(other, KEYS)),
            }
        }
        match (widget, folder, pages) {
            (Some(widget), None, None) => Ok(Entry::Widget { widget }),
            (None, Some(folder), Some(pages)) => Ok(Entry::Folder { folder, pages }),
            (None, Some(_), None) => Err(A::Error::missing_field("pages")),
            (None, None, Some(_)) => Err(A::Error::missing_field("folder")),
            (None, None, None) => Err(A::Error::custom(
                "an empty entry: give `widget`, or `folder` and `pages`",
            )),
            (Some(_), _, _) => Err(A::Error::custom(
                "an entry is a widget or a folder, not both: `widget` goes alone",
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageSpec {
    pub items: Vec<Entry>,
    /// The page's pins by item id: the cell (from 0, row by row) each is kept at. When the key
    /// is there, the page has exactly these pins.
    pub pins: Option<BTreeMap<String, u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutFile {
    pub version: u32,
    /// The phone's id. A file for another phone is refused.
    pub device: Option<String>,
    #[serde(default)]
    pub unlisted: Unlisted,
    /// The dock. Without the key, the dock stays as it is.
    pub dock: Option<Vec<Entry>>,
    #[serde(default)]
    pub page: Vec<PageSpec>,
}

/// Why a layout file was refused. Quotes of the phone's or the file's text are escaped and
/// bounded (G17).
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("the layout file is not valid: {0}")]
    Parse(String),
    #[error("the layout file is version {0}; this tidy reads version {VERSION}")]
    Version(u32),
    #[error("the layout file lists no page and no dock")]
    Empty,
    #[error("page {0} of the layout file has no items")]
    EmptyPage(usize),
    #[error("the folder {0} has no items")]
    EmptyFolder(String),
    #[error("{0} is listed twice")]
    Duplicate(String),
}

impl LayoutFile {
    /// Read a layout file.
    pub fn parse(text: &str) -> Result<Self, FileError> {
        let file: Self = toml::from_str(text).map_err(|e| FileError::Parse(e.to_string()))?;
        if file.version != VERSION {
            return Err(FileError::Version(file.version));
        }
        if file.page.is_empty() && file.dock.is_none() {
            return Err(FileError::Empty);
        }
        let mut seen = HashSet::new();
        let mut note = |id: &str| {
            if seen.insert(id.to_owned()) {
                Ok(())
            } else {
                Err(FileError::Duplicate(shown(id).to_string()))
            }
        };
        let lists = file
            .dock
            .iter()
            .map(|d| (0, d))
            .chain(file.page.iter().enumerate().map(|(i, p)| (i + 1, &p.items)));
        for (page, entries) in lists {
            if page > 0 && entries.is_empty() {
                return Err(FileError::EmptyPage(page));
            }
            for e in entries {
                match e {
                    Entry::Id(id) | Entry::Widget { widget: id } => note(id)?,
                    Entry::Folder { folder, pages } => {
                        if pages.iter().all(Vec::is_empty) {
                            return Err(FileError::EmptyFolder(shown(folder).to_string()));
                        }
                        for id in pages.iter().flatten() {
                            note(id)?;
                        }
                    }
                }
            }
        }
        Ok(file)
    }
}

/// Why a layout file does not fit the phone.
#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("the layout file names no item {0} on this phone")]
    Unknown(String),
    #[error("{0} names more than one item on this phone")]
    Ambiguous(String),
    #[error("{0} is a folder: list it as {{ folder = \"name\", pages = [...] }}")]
    FolderById(String),
    #[error(
        "{0} is not on the Home Screen. Putting an app from the App Library on it is not supported yet"
    )]
    NotOnScreen(String),
    #[error("the new folder {0} needs at least 2 items")]
    NewFolderTooSmall(String),
    #[error("the folder {0} was emptied while planning; plan the move in two steps")]
    FolderGone(String),
    #[error(
        "the file leaves {count} app(s) off the list ({first}); list them, or set unlisted = \"library\" or \"keep-end\""
    )]
    UnlistedApps { count: usize, first: String },
    #[error(
        "the file leaves {count} item(s) that are not apps off the list ({first}); web clips, widgets and other items must be listed"
    )]
    UnlistedOther { count: usize, first: String },
    #[error("the pin of {0} is on a page that does not list it")]
    PinNotListed(String),
    #[error("{0} cannot be pinned to cell {1}")]
    BadPin(String, u8),
    #[error("an edit does not apply: {0}")]
    Edit(#[from] EditError),
}

/// The text a tool prints for an item: a display id, `folder:<n>` or `anon:<hex>`. The same
/// text `tidy read` shows and the tools layer takes.
pub fn item_ref(id: &ItemId) -> String {
    match id {
        ItemId::Display(d) => d.as_str().to_owned(),
        ItemId::Folder(k) => format!("folder:{}", k.get()),
        ItemId::Anon(a) => a.as_bytes().iter().fold(String::from("anon:"), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        }),
    }
}

fn folder_name(f: &Folder) -> String {
    match f.name() {
        FolderName::Custom(n) => n.reveal().to_owned(),
        FolderName::Default {
            default_display_name,
        } => default_display_name
            .as_ref()
            .map_or_else(String::new, |n| n.reveal().to_owned()),
    }
}

/// Every folder of the layout, dock first.
fn folders(l: &Layout) -> Vec<&Folder> {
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
    dock.chain(pages).collect()
}

/// Every item id: dock, pages, and what folders hold. A folder's own id too.
fn all_ids(l: &Layout) -> Vec<ItemId> {
    let mut out: Vec<ItemId> = Vec::new();
    for t in l.dock() {
        if let DockTile::Icon(i) = t {
            out.push(i.id().clone());
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            if !matches!(t, Tile::Folder(_)) {
                out.push(t.id());
            }
        }
    }
    for f in folders(l) {
        out.push(f.id());
        out.extend(f.icons().map(|i| i.id().clone()));
    }
    out
}

/// The leaf items of the layout the file's scope covers: pages and folders, and the dock when
/// the file lists it.
fn leaves(l: &Layout, dock: bool) -> Vec<ItemId> {
    let mut out = Vec::new();
    if dock {
        for t in l.dock() {
            if let DockTile::Icon(i) = t {
                out.push(i.id().clone());
            }
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            if !matches!(t, Tile::Folder(_)) {
                out.push(t.id());
            }
        }
    }
    for f in folders(l) {
        out.extend(f.icons().map(|i| i.id().clone()));
    }
    out
}

/// The folder that holds `item`.
fn folder_holding(l: &Layout, item: &ItemId) -> Option<FolderKey> {
    folders(l)
        .into_iter()
        .find(|f| f.icons().any(|i| i.id() == item))
        .map(Folder::key)
}

/// A folder as the plan keeps it.
struct Slot {
    name: String,
    pages: Vec<Vec<ItemId>>,
    /// The folder, once it exists (an existing one, or the one the plan made).
    key: Option<FolderKey>,
}

/// A dock or page entry, resolved.
enum Want {
    Item(ItemId),
    Folder(usize),
}

struct Planner<'a> {
    s: &'a mut Session,
    slots: Vec<Slot>,
}

type Plan<T> = Result<T, PlanError>;

/// Edit `session`'s draft until it is the layout `file` names.
///
/// Items go to their places one by one, in this order: new folders, folder contents, the dock,
/// the pages, apps taken to the App Library, pins. A move that would overfill a container first
/// sends one item that does not belong there to a page at the end, so a swap between two full
/// pages works; that item then moves on to its own place, or stays as an unlisted item.
#[allow(clippy::too_many_lines)] // one pass over the file: resolve, check, then edit
pub fn plan(session: &mut Session, file: &LayoutFile) -> Plan<()> {
    let l = session.layout().clone();
    let mut by_ref: HashMap<String, Vec<ItemId>> = HashMap::new();
    for id in all_ids(&l) {
        by_ref.entry(item_ref(&id)).or_default().push(id);
    }
    let lookup = |r: &str| -> Plan<ItemId> {
        match by_ref.get(r).map(Vec::as_slice) {
            None | Some([]) => Err(PlanError::Unknown(shown(r).to_string())),
            Some([ItemId::Folder(_)]) => Err(PlanError::FolderById(shown(r).to_string())),
            Some([id]) => Ok(id.clone()),
            Some(_) => Err(PlanError::Ambiguous(shown(r).to_string())),
        }
    };

    // Resolve every entry. A folder entry claims the existing folder of its name that shares
    // the most items with it, else it is a new folder.
    let existing: Vec<(FolderKey, String, Vec<ItemId>)> = folders(&l)
        .into_iter()
        .map(|f| {
            (
                f.key(),
                folder_name(f),
                f.icons().map(|i| i.id().clone()).collect(),
            )
        })
        .collect();
    let mut claimed: HashSet<FolderKey> = HashSet::new();
    let mut slots: Vec<Slot> = Vec::new();
    let mut resolve = |entries: &[Entry]| -> Plan<Vec<Want>> {
        let mut out = Vec::new();
        for e in entries {
            match e {
                Entry::Id(r) | Entry::Widget { widget: r } => out.push(Want::Item(lookup(r)?)),
                Entry::Folder { folder, pages } => {
                    let pages: Vec<Vec<ItemId>> = pages
                        .iter()
                        .map(|p| p.iter().map(|r| lookup(r)).collect::<Plan<Vec<_>>>())
                        .collect::<Plan<_>>()?;
                    let listed: HashSet<&ItemId> = pages.iter().flatten().collect();
                    let key = existing
                        .iter()
                        .enumerate()
                        .filter(|(_, (k, n, _))| n == folder && !claimed.contains(k))
                        .max_by_key(|(at, (_, _, ids))| {
                            // Most shared items first; the earlier folder on a tie.
                            (
                                ids.iter().filter(|i| listed.contains(i)).count(),
                                std::cmp::Reverse(*at),
                            )
                        })
                        .map(|(_, (k, _, _))| *k);
                    if let Some(k) = key {
                        claimed.insert(k);
                    } else if listed.len() < 2 {
                        return Err(PlanError::NewFolderTooSmall(shown(folder).to_string()));
                    }
                    slots.push(Slot {
                        name: folder.clone(),
                        pages,
                        key,
                    });
                    out.push(Want::Folder(slots.len() - 1));
                }
            }
        }
        Ok(out)
    };
    let dock = file.dock.as_deref().map(&mut resolve).transpose()?;
    let pages: Vec<Vec<Want>> = file
        .page
        .iter()
        .map(|p| resolve(&p.items))
        .collect::<Plan<_>>()?;

    // What the file lists, to find what it leaves out.
    let mut listed: HashSet<ItemId> = HashSet::new();
    for w in dock.iter().flatten().chain(pages.iter().flatten()) {
        match w {
            Want::Item(id) => {
                listed.insert(id.clone());
            }
            Want::Folder(n) => listed.extend(slots[*n].pages.iter().flatten().cloned()),
        }
    }
    let mut apps = Vec::new();
    let mut others = Vec::new();
    for id in leaves(&l, dock.is_some()) {
        if listed.contains(&id) {
            continue;
        }
        if is_library_app(&l, &id) {
            apps.push(id);
        } else {
            others.push(id);
        }
    }
    if let Some(first) = others.first() {
        return Err(PlanError::UnlistedOther {
            count: others.len(),
            first: shown(&item_ref(first)).to_string(),
        });
    }
    if file.unlisted == Unlisted::Error
        && let Some(first) = apps.first()
    {
        return Err(PlanError::UnlistedApps {
            count: apps.len(),
            first: shown(&item_ref(first)).to_string(),
        });
    }

    let mut p = Planner { s: session, slots };
    p.new_folders()?;
    p.fill_folders()?;
    if let Some(dock) = &dock {
        p.dock(dock)?;
    }
    for (i, want) in pages.iter().enumerate() {
        p.page(i, want)?;
    }
    if file.unlisted == Unlisted::Library {
        for id in &apps {
            p.s.to_library(id)?;
        }
    }
    for (i, spec) in file.page.iter().enumerate() {
        if let Some(pins) = &spec.pins {
            p.pins(i, &pages[i], pins)?;
        }
    }
    Ok(())
}

/// Whether `id` is an app (or an offloaded app) that may leave the screen.
fn is_library_app(l: &Layout, id: &ItemId) -> bool {
    let icons = l
        .dock()
        .iter()
        .filter_map(|t| match t {
            DockTile::Icon(i) => Some(i),
            DockTile::Folder(_) => None,
        })
        .chain(
            l.pages()
                .iter()
                .flat_map(|p| p.tiles())
                .filter_map(|t| match t {
                    Tile::Icon(i) => Some(i),
                    _ => None,
                }),
        )
        .chain(folders(l).into_iter().flat_map(Folder::icons));
    icons
        .into_iter()
        .any(|i| i.id() == id && i.is_library_app())
}

impl Planner<'_> {
    fn layout(&self) -> &Layout {
        self.s.layout()
    }

    /// Send `item` to a page of its own after the last one.
    fn send_to_end(&mut self, item: &ItemId) -> Plan<()> {
        let end = self.layout().pages().len();
        match self.s.move_to_new_page(item, end) {
            Ok(_) => Ok(()),
            // The item's page vanished with it: the end is one page nearer.
            Err(EditError::IndexOutOfRange { max, .. }) => {
                self.s.move_to_new_page(item, max)?;
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    /// The items `container` holds now.
    fn holds(&self, container: Container) -> Vec<ItemId> {
        let l = self.layout();
        match container {
            Container::Dock => l.dock().iter().map(DockTile::id).collect(),
            Container::Page(key) => l
                .pages()
                .iter()
                .find(|p| p.key() == key)
                .map(|p| p.tiles().iter().map(Tile::id).collect())
                .unwrap_or_default(),
            Container::Folder { key, page } => folders(l)
                .into_iter()
                .find(|f| f.key() == key)
                .and_then(|f| f.pages().get(page))
                .map(|p| p.icons().map(|i| i.id().clone()).collect())
                .unwrap_or_default(),
        }
    }

    /// Move `item` to `index` of `container`, which should end up holding `keep`. When the move
    /// would overfill the container, one item that is not in `keep` goes to a page at the end
    /// first, and the move runs again.
    fn place(
        &mut self,
        item: &ItemId,
        container: Container,
        index: usize,
        keep: &HashSet<ItemId>,
    ) -> Plan<()> {
        if self.holds(container).get(index) == Some(item) {
            return Ok(());
        }
        loop {
            match self.s.move_item(item, Place { container, index }) {
                Ok(_) => return Ok(()),
                Err(e @ EditError::Invalid(_)) => {
                    let foreign = self
                        .holds(container)
                        .into_iter()
                        .find(|h| h != item && !keep.contains(h));
                    match foreign {
                        Some(f) => self.send_to_end(&f)?,
                        None => return Err(e.into()),
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Make the folders the file names that the phone does not have. Each starts from two of
    /// its items; the next phase fills it.
    fn new_folders(&mut self) -> Plan<()> {
        for n in 0..self.slots.len() {
            if self.slots[n].key.is_some() {
                continue;
            }
            let items: Vec<ItemId> = self.slots[n].pages.iter().flatten().cloned().collect();
            let (a, b) = (items[0].clone(), items[1].clone());
            for x in [&a, &b] {
                // A folder is made on the screen, from two icons that are not in a folder.
                if folder_holding(self.layout(), x).is_some() {
                    self.send_to_end(x)?;
                }
            }
            let name = self.slots[n].name.clone();
            self.s.create_folder(&a, &b, &name)?;
            self.slots[n].key = folder_holding(self.layout(), &a);
        }
        Ok(())
    }

    fn fill_folders(&mut self) -> Plan<()> {
        for n in 0..self.slots.len() {
            let name = self.slots[n].name.clone();
            for (fp, ids) in self.slots[n].pages.clone().iter().enumerate() {
                let keep_page: HashSet<ItemId> = ids.iter().cloned().collect();
                for (j, id) in ids.iter().enumerate() {
                    let Some(key) = self.slots[n].key.filter(|k| self.folder_exists(*k)) else {
                        return Err(PlanError::FolderGone(shown(&name).to_string()));
                    };
                    self.place(id, Container::Folder { key, page: fp }, j, &keep_page)?;
                }
            }
        }
        Ok(())
    }

    fn folder_exists(&self, key: FolderKey) -> bool {
        folders(self.layout()).iter().any(|f| f.key() == key)
    }

    fn id_of(&self, w: &Want) -> Plan<ItemId> {
        match w {
            Want::Item(id) => Ok(id.clone()),
            Want::Folder(n) => {
                let s = &self.slots[*n];
                s.key
                    .filter(|k| self.folder_exists(*k))
                    .map(ItemId::Folder)
                    .ok_or_else(|| PlanError::FolderGone(shown(&s.name).to_string()))
            }
        }
    }

    fn dock(&mut self, want: &[Want]) -> Plan<()> {
        let ids: Vec<ItemId> = want.iter().map(|w| self.id_of(w)).collect::<Plan<_>>()?;
        let keep: HashSet<ItemId> = ids.iter().cloned().collect();
        for (j, id) in ids.iter().enumerate() {
            self.place(id, Container::Dock, j, &keep)?;
        }
        Ok(())
    }

    /// Page `index` (from 0) of the file: its items in order, on the page that is now at that
    /// position, or on a new page when there is none.
    fn page(&mut self, index: usize, want: &[Want]) -> Plan<()> {
        let ids: Vec<ItemId> = want.iter().map(|w| self.id_of(w)).collect::<Plan<_>>()?;
        let keep: HashSet<ItemId> = ids.iter().cloned().collect();
        for (j, id) in ids.iter().enumerate() {
            let key: Option<PageKey> = self.layout().pages().get(index).map(|p| p.key());
            if let Some(key) = key {
                self.place(id, Container::Page(key), j, &keep)?;
            } else {
                // A page of its own, at this position. Only the first item finds none.
                self.send_to_end(id)?;
            }
        }
        Ok(())
    }

    fn pins(&mut self, index: usize, want: &[Want], pins: &BTreeMap<String, u8>) -> Plan<()> {
        let ids: Vec<ItemId> = want.iter().map(|w| self.id_of(w)).collect::<Plan<_>>()?;
        let mut desired: HashMap<ItemId, u8> = HashMap::new();
        for (r, cell) in pins {
            let id = ids
                .iter()
                .find(|i| item_ref(i) == *r)
                .ok_or_else(|| PlanError::PinNotListed(shown(r).to_string()))?;
            desired.insert(id.clone(), *cell);
        }
        let Some(page) = self.layout().pages().get(index).cloned() else {
            return Ok(());
        };
        for tile in page.tiles() {
            let id = tile.id();
            let now = self
                .layout()
                .pages()
                .get(index)
                .and_then(|p| p.pins().get(&id))
                .map(Cell::get);
            match (desired.get(&id).copied(), now) {
                (Some(c), n) if n != Some(c) => {
                    let cell = Cell::new(c)
                        .ok_or_else(|| PlanError::BadPin(shown(&item_ref(&id)).to_string(), c))?;
                    self.s.pin(&id, cell)?;
                }
                (None, Some(_)) => {
                    self.s.unpin(&id)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// `text` as a TOML string, quoted and escaped.
fn quoted(text: &str) -> String {
    toml::Value::String(text.to_owned()).to_string()
}

fn entry(item: &ItemView) -> String {
    match item.kind.as_str() {
        "folder" => {
            let pages = item
                .folder_pages
                .iter()
                .flatten()
                .map(|p| {
                    format!(
                        "[{}]",
                        p.iter().map(|i| quoted(i)).collect::<Vec<_>>().join(", ")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{{ folder = {}, pages = [{pages}] }}",
                quoted(item.name.as_deref().unwrap_or_default())
            )
        }
        "widget" | "stack" => format!("{{ widget = {} }}", quoted(&item.id)),
        _ => quoted(&item.id),
    }
}

fn list(items: &[ItemView]) -> String {
    if items.is_empty() {
        return "[]".to_owned();
    }
    let mut out = String::from("[\n");
    for i in items {
        let _ = writeln!(out, "  {},", entry(i));
    }
    out.push(']');
    out
}

/// A layout file for the layout of `view`: what `tidy read --format toml` prints. Planning it
/// on the same phone changes nothing.
pub fn export(view: &LayoutView) -> String {
    let mut out = String::new();
    out.push_str(
        "# A tidy layout file. Edit it, then run `tidy plan <file>` to see the changes.\n",
    );
    out.push_str("# Add `device = \"<id>\"` to refuse a file used on another phone.\n");
    let _ = writeln!(out, "version = {VERSION}");
    out.push_str("unlisted = \"error\"\n\n");
    let _ = writeln!(out, "dock = {}", list(&view.dock));
    for page in &view.pages {
        out.push_str("\n[[page]]\n");
        let _ = writeln!(out, "items = {}", list(&page.items));
        let pins: Vec<String> = page
            .items
            .iter()
            .filter_map(|i| i.pinned_cell.map(|c| format!("{} = {c}", quoted(&i.id))))
            .collect();
        if !pins.is_empty() {
            let _ = writeln!(out, "pins = {{ {} }}", pins.join(", "));
        }
    }
    out
}
