//! Shared helpers for the integration tests.
#![allow(dead_code)]

pub mod synth;
pub mod xml;

use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use plist::Value;
use tidy_core::{
    DecodeError, DecodeNote, DockTile, Folder, Grid, Icon, ItemId, Layout, Page, RawReply, Session,
    Tile,
};

pub fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
}

pub fn fixture_bytes(name: &str) -> Bytes {
    Bytes::from(std::fs::read(fixture_dir().join(name)).expect("fixture file"))
}

pub fn load(name: &str) -> RawReply {
    RawReply::parse(fixture_bytes(name)).expect("fixture parses")
}

/// The layout of a first read of `reply`, with the default grid.
pub fn read_layout(reply: &RawReply) -> Result<(Layout, Vec<DecodeNote>), DecodeError> {
    Session::read(reply, Arc::new(Grid::default())).map(|(s, notes)| (s.layout().clone(), notes))
}

pub fn decode_fixture(name: &str) -> (Layout, Vec<DecodeNote>) {
    read_layout(&load(name)).expect("fixture decodes")
}

pub fn xml_reply(body: &str) -> RawReply {
    RawReply::parse(Bytes::from(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">{body}</plist>"
    )))
    .expect("test xml parses")
}

pub fn page(l: &Layout, i: usize) -> &Page {
    &l.pages()[i]
}

pub fn icon_of(t: &Tile) -> &Icon {
    match t {
        Tile::Icon(i) => i,
        other => panic!("expected an icon, got {other:?}"),
    }
}

pub fn folder_of(t: &Tile) -> &Folder {
    match t {
        Tile::Folder(f) => f,
        other => panic!("expected a folder, got {other:?}"),
    }
}

pub fn display(s: &str) -> ItemId {
    ItemId::Display(tidy_core::DisplayId::parse(s).unwrap())
}

/// Every item id in reading order: dock, then pages, with folder children after their folder.
pub fn all_ids(l: &Layout) -> Vec<ItemId> {
    let mut out = Vec::new();
    let folder = |f: &Folder, out: &mut Vec<ItemId>| {
        out.push(f.id());
        out.extend(f.icons().map(|i| i.id().clone()));
    };
    for t in l.dock() {
        match t {
            DockTile::Icon(i) => out.push(i.id().clone()),
            DockTile::Folder(f) => folder(f, &mut out),
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            match t {
                Tile::Folder(f) => folder(f, &mut out),
                other => out.push(other.id()),
            }
        }
    }
    out
}

pub fn folders(l: &Layout) -> Vec<&Folder> {
    let mut out: Vec<&Folder> = l
        .dock()
        .iter()
        .filter_map(|t| {
            if let DockTile::Folder(f) = t {
                Some(f)
            } else {
                None
            }
        })
        .collect();
    for p in l.pages() {
        out.extend(p.tiles().iter().filter_map(|t| {
            if let Tile::Folder(f) = t {
                Some(f)
            } else {
                None
            }
        }));
    }
    out
}

pub fn get<'a>(raw: &'a tidy_core::RawDict, key: &str) -> &'a Value {
    raw.get(key).unwrap_or_else(|| panic!("missing key {key}"))
}
