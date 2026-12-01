//! The raw tree a write sends for a layout, in the top-level form of the read it came from
//! (O§5, O§6). [`Session::compare_readback`](crate::Session::compare_readback) compares a readback with this tree.
//!
//! It follows the pass-through rule (O§2.4): an icon, a widget, a stack and an opaque tile go out
//! as their raw dictionary, unchanged. A folder is its raw dictionary with `iconLists` and a
//! string `displayName` replaced, `iconType` dropped and `listType: "folder"` set (P5). A
//! container decode does not fully model goes out as its raw entries. A page with pins lists
//! its tiles in screen order (P19). Empty pages are left out (P17).
//!
//! The payload builder (PR 6) also fills `uniqueIdentifier` of a configured single widget from
//! its selection (P12). This tree does not: a readback with that id still matches, through the
//! `SingleWidgetIdMissing` transform. When PR 6 lands, the readback compares with the payload's
//! own tree.

use plist::{Dictionary, Value};

use crate::canon::{non_empty, screen_order};
use crate::compare::WriteFacts;
use crate::id::BundleId;
use crate::item::{DockTile, Folder, FolderName, Tile};
use crate::layout::{Layout, TopForm};

/// The tree the write of `l` sends, in the form of the read `l` came from. In the dictionary
/// form, `ignored` is the sorted `ignored` list of `used`, as the payload builder sends it.
pub(crate) fn target_tree(l: &Layout, used: &WriteFacts) -> Value {
    let dock = match l.dock_exact() {
        Some(e) => e.entries.to_vec(),
        None => l.dock().iter().map(dock_value).collect(),
    };
    let pages: Vec<Value> = non_empty(l)
        .map(|p| {
            Value::Array(match &p.exact {
                Some(e) => e.entries.to_vec(),
                None => screen_order(l.grid(), p)
                    .into_iter()
                    .map(tile_value)
                    .collect(),
            })
        })
        .collect();
    match l.form() {
        TopForm::Verbatim(root) => (**root).clone(),
        TopForm::List => {
            let mut out = Vec::with_capacity(pages.len() + 1);
            out.push(Value::Array(dock));
            out.extend(pages);
            Value::Array(out)
        }
        TopForm::Dict { ignored } => {
            let mut d = Dictionary::new();
            d.insert("buttonBar".to_owned(), Value::Array(dock));
            d.insert("iconLists".to_owned(), Value::Array(pages));
            if *ignored {
                let mut ids: Vec<&str> = used.ignored().iter().map(BundleId::as_str).collect();
                ids.sort_unstable();
                let ids = ids.into_iter().map(|s| Value::String(s.to_owned()));
                d.insert("ignored".to_owned(), Value::Array(ids.collect()));
            }
            Value::Dictionary(d)
        }
    }
}

fn dock_value(t: &DockTile) -> Value {
    match t {
        DockTile::Icon(i) => Value::Dictionary(i.raw().as_dictionary().clone()),
        DockTile::Folder(f) => folder_value(f),
    }
}

fn tile_value(t: &Tile) -> Value {
    let raw = match t {
        Tile::Folder(f) => return folder_value(f),
        Tile::Icon(i) => i.raw(),
        Tile::Widget(w) => w.raw(),
        Tile::Opaque(o) => o.raw(),
    };
    Value::Dictionary(raw.as_dictionary().clone())
}

/// O§2.4: the read's keys in their order, `iconLists` and `displayName` replaced, `iconType`
/// dropped, `listType: "folder"` set. Keys the read did not have go at the end.
fn folder_value(f: &Folder) -> Value {
    let lists = Value::Array(
        f.pages()
            .iter()
            .map(|p| {
                Value::Array(
                    p.icons()
                        .map(|i| Value::Dictionary(i.raw().as_dictionary().clone()))
                        .collect(),
                )
            })
            .collect(),
    );
    let name = match f.name() {
        FolderName::Custom(n) => Some(Value::String(n.as_str().to_owned())),
        FolderName::Default { .. } => None,
    };
    let mut own: Vec<(&str, Value)> = vec![("iconLists", lists), ("listType", "folder".into())];
    if let Some(n) = name {
        own.push(("displayName", n));
    }
    let mut out = Dictionary::new();
    for k in f.key_order() {
        if let Some(i) = own.iter().position(|(o, _)| o == k) {
            let (o, v) = own.swap_remove(i);
            out.insert(o.to_owned(), v);
        } else if let Some(v) = f.rest().get(k) {
            out.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in f.rest().as_dictionary() {
        if !out.contains_key(k) {
            out.insert(k.clone(), v.clone());
        }
    }
    for (o, v) in own {
        out.insert(o.to_owned(), v);
    }
    Value::Dictionary(out)
}
