//! Layouts from a small spec with explicit item names, decoded through the real decoder.
//!
//! `synth` numbers items in reading order, so two states never share ids. A readback test needs
//! the same item in two layouts, so here every item carries its own name. Synthetic ids only.
#![allow(dead_code)]

use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use tidy_core::{Grid, Layout, RawReply, Session};

#[derive(Clone, Debug, PartialEq)]
pub enum It {
    /// `com.example.<name>`, bundle and display id alike.
    App(String),
    /// `displayIdentifier` only (P9).
    Offloaded(String),
    /// A web clip with display id `clip.<name>`.
    Clip(String),
    /// A Safari web app with display id `web.<name>`.
    WebApp(String),
    /// A single widget with display id `widget.<name>`.
    Widget {
        name: String,
        size: &'static str,
        unique: Option<String>,
        selected: Option<String>,
    },
    /// A stack with display id `stack.<name>`, elements `<name>.e<i>`.
    Stack {
        name: String,
        size: &'static str,
        elements: Vec<String>,
        selected: Option<String>,
    },
    /// A folder named `name`; each page is a list of app names.
    Folder {
        name: String,
        pages: Vec<Vec<String>>,
    },
    /// Any plist value, as the phone would send it.
    Raw(Value),
}

pub fn app(n: &str) -> It {
    It::App(n.to_owned())
}

pub fn apps(names: &[&str]) -> Vec<It> {
    names.iter().map(|n| app(n)).collect()
}

pub fn off(n: &str) -> It {
    It::Offloaded(n.to_owned())
}

pub fn clip(n: &str) -> It {
    It::Clip(n.to_owned())
}

pub fn web_app(n: &str) -> It {
    It::WebApp(n.to_owned())
}

pub fn widget(n: &str, size: &'static str) -> It {
    It::Widget {
        name: n.to_owned(),
        size,
        unique: None,
        selected: None,
    }
}

pub fn widget_with(
    n: &str,
    size: &'static str,
    unique: Option<&str>,
    selected: Option<&str>,
) -> It {
    It::Widget {
        name: n.to_owned(),
        size,
        unique: unique.map(str::to_owned),
        selected: selected.map(str::to_owned),
    }
}

pub fn stack(n: &str, elements: &[&str], selected: Option<&str>) -> It {
    It::Stack {
        name: n.to_owned(),
        size: "medium",
        elements: elements.iter().map(|e| (*e).to_owned()).collect(),
        selected: selected.map(str::to_owned),
    }
}

pub fn raw(v: Value) -> It {
    It::Raw(v)
}

pub fn folder(name: &str, pages: &[&[&str]]) -> It {
    It::Folder {
        name: name.to_owned(),
        pages: pages
            .iter()
            .map(|p| p.iter().map(|a| (*a).to_owned()).collect())
            .collect(),
    }
}

/// The dock and the pages of a layout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spec {
    pub dock: Vec<It>,
    pub pages: Vec<Vec<It>>,
}

impl Spec {
    pub fn new(dock: Vec<It>, pages: Vec<Vec<It>>) -> Self {
        Self { dock, pages }
    }

    pub fn layout(&self) -> Layout {
        Session::read(
            &self.reply(),
            Arc::new(Grid::default()),
            &tidy_core::Looks::new(),
        )
        .expect("spec decodes")
        .0
        .layout()
        .clone()
    }

    pub fn reply(&self) -> RawReply {
        let mut out = vec![Value::Array(self.dock.iter().map(value).collect())];
        out.extend(
            self.pages
                .iter()
                .map(|p| Value::Array(p.iter().map(value).collect())),
        );
        let mut bytes = Vec::new();
        Value::Array(out).to_writer_binary(&mut bytes).unwrap();
        RawReply::parse(Bytes::from(bytes)).unwrap()
    }
}

pub fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

pub fn dict(pairs: Vec<(&str, Value)>) -> Value {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.insert(k.to_owned(), v);
    }
    Value::Dictionary(d)
}

fn app_value(n: &str) -> Value {
    let id = format!("com.example.{n}");
    dict(vec![
        ("bundleIdentifier", s(&id)),
        ("displayIdentifier", s(&id)),
    ])
}

/// A folder child: an app, or a web clip when the name starts with `clip:`.
fn folder_child(n: &str) -> Value {
    match n.strip_prefix("clip:") {
        Some(c) => value(&It::Clip(c.to_owned())),
        None => app_value(n),
    }
}

/// The plist value of `it`.
pub fn value(it: &It) -> Value {
    match it {
        It::Raw(v) => v.clone(),
        It::App(n) => app_value(n),
        It::Offloaded(n) => dict(vec![("displayIdentifier", s(&format!("com.example.{n}")))]),
        It::Clip(n) => dict(vec![
            ("displayIdentifier", s(&format!("clip.{n}"))),
            ("webClipURL", s("https://example.test/")),
        ]),
        It::WebApp(n) => dict(vec![
            ("bundleIdentifier", s("com.apple.mobilesafari")),
            ("displayIdentifier", s(&format!("web.{n}"))),
        ]),
        It::Widget {
            name,
            size,
            unique,
            selected,
        } => {
            let mut p = vec![
                ("elementType", s("widget")),
                ("iconType", s("custom")),
                ("bundleIdentifier", s("com.example.ext.widget")),
                ("containerBundleIdentifier", s("com.example.ext")),
                ("widgetIdentifier", s("example.kind")),
                ("displayIdentifier", s(&format!("widget.{name}"))),
                ("gridSize", s(size)),
            ];
            if let Some(u) = unique {
                p.push(("uniqueIdentifier", s(u)));
            }
            if let Some(x) = selected {
                p.push(("userSelectedElementIdentifier", s(x)));
            }
            dict(p)
        }
        It::Stack {
            name,
            size,
            elements,
            selected,
        } => {
            let elems = elements
                .iter()
                .map(|e| {
                    dict(vec![
                        ("uniqueIdentifier", s(e)),
                        ("bundleIdentifier", s("com.example.ext.widget")),
                        ("containerBundleIdentifier", s("com.example.ext")),
                        ("widgetIdentifier", s("example.kind")),
                    ])
                })
                .collect();
            let mut p = vec![
                ("iconType", s("custom")),
                ("displayIdentifier", s(&format!("stack.{name}"))),
                ("gridSize", s(size)),
                ("elements", Value::Array(elems)),
            ];
            if let Some(x) = selected {
                p.push(("userSelectedElementIdentifier", s(x)));
            }
            dict(p)
        }
        It::Folder { name, pages } => dict(vec![
            ("displayName", s(name)),
            ("listType", s("folder")),
            (
                "iconLists",
                Value::Array(
                    pages
                        .iter()
                        .map(|p| Value::Array(p.iter().map(|a| folder_child(a)).collect()))
                        .collect(),
                ),
            ),
        ]),
    }
}
