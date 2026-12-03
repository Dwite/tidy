//! From a phone read to a view, and from edit ops to a planned session.
//!
//! An item reference is the text [`item_ref`] prints for an [`ItemId`]. A reference resolves by
//! a scan of the layout, never by parsing: an id that two items print alike (a display id spelled
//! `folder:3`, say) is refused as ambiguous, never attached to one of them (G5).

use std::fmt::Write as _;
use std::sync::Arc;

use tidy_core::{
    Cell, Container, DockTile, EditError, Folder, FolderName, Grid, ItemId, ItemKind, Layout,
    Looks, Names, Place, RawReply, Session, Tile, WidgetSize, diff,
};

use super::error::ToolError;
use super::view::{EditOp, GridView, ItemView, LayoutView, NOTICE, PageView, Target};

/// The reference of an item: its display id, `folder:<n>`, or `anon:<32 hex digits>`.
pub(crate) fn item_ref(id: &ItemId) -> String {
    match id {
        ItemId::Display(d) => d.as_str().to_owned(),
        ItemId::Folder(k) => format!("folder:{}", k.get()),
        ItemId::Anon(a) => a.as_bytes().iter().fold(String::from("anon:"), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        }),
    }
}

fn kind_word(k: ItemKind) -> &'static str {
    match k {
        ItemKind::App => "app",
        ItemKind::WebClip => "web_clip",
        ItemKind::WebApp => "web_app",
        ItemKind::OtherIcon => "other_icon",
        ItemKind::Widget => "widget",
        ItemKind::Stack => "stack",
        ItemKind::Opaque => "opaque",
        ItemKind::Folder => "folder",
    }
}

fn size_word(s: WidgetSize) -> &'static str {
    match s {
        WidgetSize::Small => "small",
        WidgetSize::Medium => "medium",
        WidgetSize::Large => "large",
        WidgetSize::ExtraLarge => "extra_large",
    }
}

fn folder_name(f: &Folder) -> Option<String> {
    match f.name() {
        FolderName::Custom(n) => Some(n.reveal().to_owned()),
        FolderName::Default {
            default_display_name,
        } => default_display_name.as_ref().map(|n| n.reveal().to_owned()),
    }
}

fn folder_view(f: &Folder) -> ItemView {
    ItemView {
        id: item_ref(&f.id()),
        kind: "folder".to_owned(),
        name: folder_name(f),
        size: None,
        pinned_cell: None,
        folder_pages: Some(
            f.pages()
                .iter()
                .map(|p| p.icons().map(|i| item_ref(i.id())).collect())
                .collect(),
        ),
    }
}

fn tile_view(t: &Tile, pinned: Option<Cell>) -> ItemView {
    let mut v = match t {
        Tile::Folder(f) => folder_view(f),
        _ => ItemView {
            id: item_ref(&t.id()),
            kind: kind_word(ItemKind::of(t)).to_owned(),
            name: None,
            size: match t {
                Tile::Widget(w) => Some(size_word(w.size()).to_owned()),
                _ => None,
            },
            pinned_cell: None,
            folder_pages: None,
        },
    };
    v.pinned_cell = pinned.map(Cell::get);
    v
}

/// The view of `layout`, read as `base`.
pub(crate) fn layout_view(layout: &Layout, base: &RawReply) -> LayoutView {
    let g = layout.grid();
    LayoutView {
        base: base.content_digest().to_hex(),
        grid: GridView {
            cols: g.cols,
            rows: g.rows,
            dock_slots: g.dock_slots,
            folder_page_slots: g.folder_page_slots,
        },
        dock: layout
            .dock()
            .iter()
            .map(|t| match t {
                DockTile::Folder(f) => folder_view(f),
                DockTile::Icon(_) => tile_view(&t.clone().into_tile(), None),
            })
            .collect(),
        pages: layout
            .pages()
            .iter()
            .enumerate()
            .map(|(i, p)| PageView {
                page: i + 1,
                locked: p.lock().is_some(),
                items: p
                    .tiles()
                    .iter()
                    .map(|t| tile_view(t, p.pins().get(&t.id())))
                    .collect(),
            })
            .collect(),
        view_only: layout.read_only().is_some(),
        notice: NOTICE.to_owned(),
    }
}

/// Every item id of `l`: dock, pages, and the icons in folders.
fn all_ids(l: &Layout) -> Vec<ItemId> {
    fn folder(f: &Folder, out: &mut Vec<ItemId>) {
        out.push(f.id());
        out.extend(f.icons().map(|i| i.id().clone()));
    }
    let mut out = Vec::new();
    for t in l.dock() {
        match t {
            DockTile::Folder(f) => folder(f, &mut out),
            DockTile::Icon(i) => out.push(i.id().clone()),
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            match t {
                Tile::Folder(f) => folder(f, &mut out),
                _ => out.push(t.id()),
            }
        }
    }
    out
}

/// The one item of `l` that prints as `r`.
fn resolve(l: &Layout, r: &str) -> Result<ItemId, String> {
    let mut found = all_ids(l).into_iter().filter(|id| item_ref(id) == r);
    match (found.next(), found.next()) {
        (Some(id), None) => Ok(id),
        (None, _) => Err("no item has that id".to_owned()),
        (Some(_), Some(_)) => Err("two items have that id".to_owned()),
    }
}

fn folder_key(l: &Layout, r: &str) -> Result<tidy_core::FolderKey, String> {
    match resolve(l, r)? {
        ItemId::Folder(k) => Ok(k),
        _ => Err("that item is not a folder".to_owned()),
    }
}

/// A position from 1, as an index from 0. `None` asks for the end.
fn index(position: Option<u16>) -> Result<usize, String> {
    match position {
        None => Ok(usize::MAX),
        Some(0) => Err("positions start at 1".to_owned()),
        Some(n) => Ok(usize::from(n) - 1),
    }
}

/// A page number from 1, as the key of that page.
fn page_key(l: &Layout, page: u16) -> Result<tidy_core::PageKey, String> {
    usize::from(page)
        .checked_sub(1)
        .and_then(|i| l.pages().get(i))
        .map(|p| p.key())
        .ok_or_else(|| "no such page".to_owned())
}

fn edit_text(e: &EditError) -> String {
    e.to_string()
}

/// Run `f` with `at`; when `at` asked for the end (`usize::MAX`) and the container is shorter,
/// run it again at the container's end.
fn at_end<T>(at: usize, mut f: impl FnMut(usize) -> Result<T, EditError>) -> Result<T, EditError> {
    match f(at) {
        Err(EditError::IndexOutOfRange { max, .. }) if at == usize::MAX => f(max),
        other => other,
    }
}

fn apply_op(s: &mut Session, op: &EditOp) -> Result<(), String> {
    let l = s.layout().clone();
    match op {
        EditOp::Move { item, to } => {
            let id = resolve(&l, item)?;
            match to {
                Target::NewPage { page } => {
                    let i = index(Some(*page))?;
                    s.move_to_new_page(&id, i)
                        .map(drop)
                        .map_err(|e| edit_text(&e))
                }
                Target::Dock { position } => {
                    let at = index(*position)?;
                    at_end(at, |index| {
                        s.move_item(
                            &id,
                            Place {
                                container: Container::Dock,
                                index,
                            },
                        )
                        .map(drop)
                    })
                    .map_err(|e| edit_text(&e))
                }
                Target::Page { page, position } => {
                    let key = page_key(&l, *page)?;
                    let at = index(*position)?;
                    at_end(at, |index| {
                        s.move_item(
                            &id,
                            Place {
                                container: Container::Page(key),
                                index,
                            },
                        )
                        .map(drop)
                    })
                    .map_err(|e| edit_text(&e))
                }
                Target::Folder {
                    folder,
                    page,
                    position,
                } => {
                    let key = folder_key(&l, folder)?;
                    let page = index(Some(page.unwrap_or(1)))?;
                    let at = index(*position)?;
                    at_end(at, |index| {
                        s.move_item(
                            &id,
                            Place {
                                container: Container::Folder { key, page },
                                index,
                            },
                        )
                        .map(drop)
                    })
                    .map_err(|e| edit_text(&e))
                }
            }
        }
        EditOp::ToLibrary { item } => {
            let id = resolve(&l, item)?;
            s.to_library(&id).map(drop).map_err(|e| edit_text(&e))
        }
        EditOp::CreateFolder { item, onto, name } => {
            let dragged = resolve(&l, item)?;
            let onto = resolve(&l, onto)?;
            s.create_folder(&dragged, &onto, name)
                .map(drop)
                .map_err(|e| edit_text(&e))
        }
        EditOp::RenameFolder { folder, name } => {
            let key = folder_key(&l, folder)?;
            s.rename_folder(key, name)
                .map(drop)
                .map_err(|e| edit_text(&e))
        }
        EditOp::DissolveFolder { folder } => {
            let key = folder_key(&l, folder)?;
            s.dissolve_folder(key).map(drop).map_err(|e| edit_text(&e))
        }
        EditOp::Pin { item, cell } => {
            let id = resolve(&l, item)?;
            let cell = Cell::new(*cell).ok_or_else(|| "no such cell".to_owned())?;
            s.pin(&id, cell).map(drop).map_err(|e| edit_text(&e))
        }
        EditOp::Unpin { item } => {
            let id = resolve(&l, item)?;
            s.unpin(&id).map(drop).map_err(|e| edit_text(&e))
        }
    }
}

/// A session on `reply` whose draft is `ops` applied in order. Pure: the same reply, grid and
/// ops give the same draft. `looks` is the phone's record of answers when the session is for a
/// write, and a fresh one when it is only for a view.
pub(crate) fn plan(
    reply: &RawReply,
    grid: Arc<Grid>,
    looks: &Looks,
    ops: &[EditOp],
) -> Result<Session, ToolError> {
    let (mut s, _) = Session::read(reply, grid, looks).map_err(|e| ToolError::decode(&e))?;
    if s.layout().read_only().is_some() {
        return Err(ToolError::ViewOnly);
    }
    for (n, op) in ops.iter().enumerate() {
        apply_op(&mut s, op).map_err(|reason| ToolError::Edit { op: n + 1, reason })?;
    }
    Ok(s)
}

/// tidy's own lines for what `s`'s draft changes on its base.
pub(crate) fn describe(s: &Session) -> Vec<String> {
    let names = Names::for_layouts(s.base(), s.layout());
    diff(s.base(), s.layout())
        .iter()
        .map(|c| c.describe(&names))
        .collect()
}
