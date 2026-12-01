//! Builders for unit tests. Synthetic ids only.

use std::sync::Arc;

use plist::{Dictionary, Value};

use crate::id::{BundleId, DisplayId, ItemId, KeyAlloc};
use crate::item::{
    DockTile, Folder, FolderName, FolderPage, Icon, IconKind, Opaque, Shape, Tile, Widget,
    WidgetBody, WidgetSize,
};
use crate::layout::{Grid, Layout, Page, PageLock, Pins};
use crate::nonempty::NonEmptyVec;
use crate::raw::RawDict;
use crate::text::PrivateText;

fn raw(pairs: &[(&str, &str)]) -> RawDict {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.insert((*k).to_owned(), Value::String((*v).to_owned()));
    }
    RawDict::new(d)
}

pub fn name(n: u32) -> String {
    format!("com.example.app{n}")
}

pub fn id(n: u32) -> ItemId {
    ItemId::Display(DisplayId::parse(&name(n)).unwrap())
}

pub fn app(n: u32) -> Icon {
    let s = name(n);
    Icon {
        id: id(n),
        kind: IconKind::App {
            bundle: BundleId::parse(&s).unwrap(),
        },
        raw: raw(&[("displayIdentifier", &s), ("bundleIdentifier", &s)]),
    }
}

pub fn offloaded(n: u32) -> Icon {
    let s = name(n);
    Icon {
        id: id(n),
        kind: IconKind::Offloaded,
        raw: raw(&[("displayIdentifier", &s)]),
    }
}

pub fn web_clip(n: u32) -> Icon {
    let s = name(n);
    Icon {
        id: id(n),
        kind: IconKind::WebClip,
        raw: raw(&[
            ("displayIdentifier", &s),
            ("webClipURL", "https://example.test/"),
        ]),
    }
}

pub fn unknown(n: u32) -> Icon {
    Icon {
        id: id(n),
        kind: IconKind::Unknown,
        raw: raw(&[("displayIdentifier", &name(n))]),
    }
}

pub fn widget(size: WidgetSize, n: u32) -> Widget {
    let s = name(n);
    Widget {
        id: id(n),
        display: DisplayId::parse(&s).unwrap(),
        size,
        body: WidgetBody::Single {
            unique: None,
            selected: None,
        },
        raw: raw(&[("displayIdentifier", &s)]),
    }
}

pub fn opaque(n: u32, footprint: Option<Shape>) -> Opaque {
    Opaque {
        id: id(n),
        footprint,
        raw: raw(&[("displayIdentifier", &name(n))]),
    }
}

pub fn icon(n: u32) -> Tile {
    Tile::Icon(app(n))
}

pub fn wid(size: WidgetSize, n: u32) -> Tile {
    Tile::Widget(widget(size, n))
}

/// A folder with the given pages of app numbers.
pub fn folder(keys: &mut KeyAlloc, pages: &[&[u32]]) -> Folder {
    Folder {
        key: keys.folder().unwrap(),
        name: FolderName::Custom(PrivateText::from("Folder")),
        pages: pages
            .iter()
            .map(|p| FolderPage(NonEmptyVec::new(p.iter().map(|n| app(*n)).collect()).unwrap()))
            .collect(),
        rest: RawDict::new(Dictionary::new()),
        key_order: Arc::from(vec!["displayName".to_owned(), "iconLists".to_owned()]),
    }
}

pub fn page(keys: &mut KeyAlloc, tiles: Vec<Tile>) -> Arc<Page> {
    Arc::new(Page::new(keys.page().unwrap(), tiles, Pins::default()))
}

/// A page of apps `first..first + n`.
pub fn apps_page(keys: &mut KeyAlloc, first: u32, n: u32) -> Arc<Page> {
    page(keys, (first..first + n).map(icon).collect())
}

pub fn locked(p: &Arc<Page>, lock: PageLock) -> Arc<Page> {
    let mut page = (**p).clone();
    page.lock = Some(lock);
    Arc::new(page)
}

pub fn dock(icons: &[u32]) -> Vec<DockTile> {
    icons.iter().map(|n| DockTile::Icon(app(*n))).collect()
}

pub fn layout(dock: Vec<DockTile>, pages: Vec<Arc<Page>>) -> Layout {
    Layout::new(Arc::new(Grid::default()), Arc::new(dock), pages).unwrap()
}
