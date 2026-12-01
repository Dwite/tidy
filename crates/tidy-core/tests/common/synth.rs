//! Synthetic Home Screen states for edit tests and benches. Fictional ids only.
//!
//! A `Shape` list describes a state. `state` numbers the items in reading order, so ids are unique,
//! writes the state as an XML plist and decodes it. Nothing here comes from a real phone.
#![allow(dead_code)]

use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use tidy_core::{Grid, RawReply, Session};

#[derive(Clone, Debug)]
pub enum Shape {
    App,
    Offloaded,
    WebClip,
    WebApp,
    /// `small`, `medium`, `large`.
    Widget(&'static str),
    Stack,
    /// `elementType` we do not know, with a known `gridSize`.
    OpaqueSized,
    /// Unknown `elementType`, no `gridSize`: the page locks.
    OpaqueUnsized,
    /// Folder pages, each a count of icons. No pages writes `iconLists: []`.
    Folder(Vec<usize>),
    /// A bare string, not a dictionary: decode keeps no tile for it, and the page locks.
    Bare,
    /// A list that holds a dictionary `{x, y}`: decode keeps no tile for it, and the page locks.
    Nested,
    /// The app of the item before it once more: when that item is an app, decode gives both
    /// copies an anonymous id.
    Twin,
}

fn dict(pairs: Vec<(&str, Value)>) -> Value {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.insert(k.to_owned(), v);
    }
    Value::Dictionary(d)
}

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn app(n: &mut u32) -> Value {
    *n += 1;
    let id = format!("com.example.app{n}");
    dict(vec![
        ("bundleIdentifier", s(&id)),
        ("displayIdentifier", s(&id)),
    ])
}

fn item(shape: &Shape, n: &mut u32) -> Value {
    match shape {
        Shape::App => app(n),
        Shape::Offloaded => {
            *n += 1;
            dict(vec![(
                "displayIdentifier",
                s(&format!("com.example.off{n}")),
            )])
        }
        Shape::WebClip => {
            *n += 1;
            dict(vec![
                ("displayIdentifier", s(&format!("com.example.clip{n}"))),
                ("webClipURL", s("https://example.test/")),
            ])
        }
        Shape::WebApp => {
            *n += 1;
            dict(vec![
                ("bundleIdentifier", s("com.apple.mobilesafari")),
                ("displayIdentifier", s(&format!("com.example.web{n}"))),
            ])
        }
        Shape::Widget(size) => {
            *n += 1;
            dict(vec![
                ("elementType", s("widget")),
                ("iconType", s("custom")),
                ("displayIdentifier", s(&format!("com.example.widget{n}"))),
                ("gridSize", s(size)),
            ])
        }
        Shape::Stack => {
            *n += 1;
            let inner = dict(vec![("uniqueIdentifier", s(&format!("el{n}")))]);
            dict(vec![
                ("elementType", s("widget")),
                ("iconType", s("custom")),
                ("displayIdentifier", s(&format!("com.example.stack{n}"))),
                ("gridSize", s("medium")),
                ("elements", Value::Array(vec![inner])),
            ])
        }
        Shape::OpaqueSized | Shape::OpaqueUnsized => {
            *n += 1;
            let mut pairs = vec![
                ("elementType", s("appPredictions")),
                ("displayIdentifier", s(&format!("com.example.opaque{n}"))),
            ];
            if matches!(shape, Shape::OpaqueSized) {
                pairs.push(("gridSize", s("small")));
            }
            dict(pairs)
        }
        Shape::Bare => s("bare"),
        Shape::Nested => Value::Array(vec![dict(vec![
            ("x", Value::Integer(1.into())),
            ("y", Value::Integer(2.into())),
        ])]),
        Shape::Twin => {
            let id = format!("com.example.app{n}");
            dict(vec![
                ("bundleIdentifier", s(&id)),
                ("displayIdentifier", s(&id)),
            ])
        }
        Shape::Folder(pages) => {
            *n += 1;
            let lists: Vec<Value> = pages
                .iter()
                .map(|c| Value::Array((0..*c).map(|_| app(n)).collect()))
                .collect();
            dict(vec![
                ("displayName", s(&format!("Folder {n}"))),
                ("listType", s("folder")),
                ("iconLists", Value::Array(lists)),
            ])
        }
    }
}

/// The reply value: the dock, then the pages (spec §2.1 list form).
pub fn value(dock: &[Shape], pages: &[Vec<Shape>]) -> Value {
    let mut n = 0;
    let mut out = vec![Value::Array(dock.iter().map(|d| item(d, &mut n)).collect())];
    for p in pages {
        out.push(Value::Array(p.iter().map(|t| item(t, &mut n)).collect()));
    }
    Value::Array(out)
}

pub fn reply(dock: &[Shape], pages: &[Vec<Shape>]) -> RawReply {
    let mut bytes = Vec::new();
    value(dock, pages)
        .to_writer_binary(&mut bytes)
        .expect("binary writes");
    RawReply::parse(Bytes::from(bytes)).expect("synthetic reply parses")
}

/// Open a session on a synthetic state with the default grid.
pub fn state(dock: &[Shape], pages: &[Vec<Shape>]) -> Session {
    Session::read(
        &reply(dock, pages),
        Arc::new(Grid::default()),
        &tidy_core::Looks::new(),
    )
    .expect("synthetic state decodes")
    .0
}
