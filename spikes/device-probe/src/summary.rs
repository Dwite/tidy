//! Structural summary of a getIconState reply.
//!
//! Prints counts and key names only. Key names are Apple's schema; values
//! such as bundle ids and folder names are never printed.

use std::collections::BTreeMap;

use plist::Value;

#[derive(Default)]
pub struct Summary {
    dock: usize,
    pages: Vec<usize>,
    apps: usize,
    folders: usize,
    folder_pages: usize,
    folder_items: usize,
    widgets: usize,
    widget_sizes: BTreeMap<String, usize>,
    other: usize,
    /// Sorted key set of each dictionary item -> count.
    shapes: BTreeMap<String, usize>,
}

enum Kind {
    App,
    Folder,
    Widget,
    Other,
}

impl Summary {
    pub fn of(state: &Value) -> Result<Self, String> {
        let lists = state.as_array().ok_or_else(|| {
            format!(
                "expected an array at the top level, got {}",
                type_name(state)
            )
        })?;
        let mut s = Self::default();
        for (i, list) in lists.iter().enumerate() {
            let items = list.as_array().map(Vec::as_slice).unwrap_or_default();
            if i == 0 {
                s.dock = items.len();
            } else {
                s.pages.push(items.len());
            }
            for item in items {
                s.visit(item, false);
            }
        }
        Ok(s)
    }

    fn visit(&mut self, item: &Value, in_folder: bool) {
        if let Some(dict) = item.as_dictionary() {
            let mut keys: Vec<&str> = dict.keys().map(String::as_str).collect();
            keys.sort_unstable();
            *self.shapes.entry(keys.join(",")).or_default() += 1;
        }
        if in_folder {
            self.folder_items += 1;
        }
        match classify(item) {
            Kind::App => self.apps += 1,
            Kind::Other => self.other += 1,
            Kind::Widget => {
                self.widgets += 1;
                let size = item
                    .as_dictionary()
                    .and_then(|d| d.get("gridSize"))
                    .and_then(Value::as_string)
                    .unwrap_or("?");
                *self.widget_sizes.entry(size.to_string()).or_default() += 1;
            }
            Kind::Folder => {
                self.folders += 1;
                let pages = item
                    .as_dictionary()
                    .and_then(|d| d.get("iconLists"))
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                self.folder_pages += pages.len();
                for page in pages {
                    for inner in page.as_array().map(Vec::as_slice).unwrap_or_default() {
                        self.visit(inner, true);
                    }
                }
            }
        }
    }

    pub fn print(&self) {
        println!("summary:");
        println!("  dock items:       {}", self.dock);
        println!("  pages:            {}", self.pages.len());
        println!("  items per page:   {:?}", self.pages);
        println!("  apps (incl. in folders): {}", self.apps);
        println!(
            "  folders:          {} ({} folder pages, {} items inside)",
            self.folders, self.folder_pages, self.folder_items
        );
        println!(
            "  widgets:          {} by gridSize {:?}",
            self.widgets, self.widget_sizes
        );
        println!("  unclassified:     {}", self.other);
        println!("  item key-shapes (keys -> count):");
        for (shape, n) in &self.shapes {
            println!("    {n:>4}  [{shape}]");
        }
    }
}

/// Order follows docs/design/icon-state.md section 3: widget and stack
/// shapes first, then an explicit folder marker. On iOS 26, widgets, stacks
/// and some apps carry an (often empty) `iconLists`, so that key alone never
/// makes an item a folder.
fn classify(item: &Value) -> Kind {
    let Some(d) = item.as_dictionary() else {
        // Older formats list apps as bare bundle id strings.
        return if item.as_string().is_some() {
            Kind::App
        } else {
            Kind::Other
        };
    };
    let string = |key: &str| d.get(key).and_then(Value::as_string);
    let icon_type = string("iconType");
    if d.contains_key("elementType")
        || d.contains_key("elements")
        || d.contains_key("gridSize")
        || matches!(icon_type, Some("custom" | "widget"))
    {
        Kind::Widget
    } else if string("listType") == Some("folder") || icon_type == Some("folder") {
        Kind::Folder
    } else if d.contains_key("bundleIdentifier") || d.contains_key("displayIdentifier") {
        Kind::App
    } else {
        Kind::Other
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Array(_) => "array",
        Value::Dictionary(_) => "dictionary",
        Value::Boolean(_) => "boolean",
        Value::Data(_) => "data",
        Value::Date(_) => "date",
        Value::Real(_) => "real",
        Value::Integer(_) => "integer",
        Value::String(_) => "string",
        Value::Uid(_) => "uid",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(pairs: &[(&str, Value)]) -> Value {
        Value::Dictionary(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        )
    }

    #[test]
    fn counts_dock_pages_folders_and_widgets() {
        let app = |id: &str| dict(&[("bundleIdentifier", Value::String(id.into()))]);
        let folder = dict(&[
            ("listType", Value::String("folder".into())),
            ("displayName", Value::String("F".into())),
            (
                "iconLists",
                Value::Array(vec![
                    Value::Array(vec![app("a"), app("b")]),
                    Value::Array(vec![app("c")]),
                ]),
            ),
        ]);
        let widget = dict(&[
            ("iconType", Value::String("custom".into())),
            ("gridSize", Value::String("medium".into())),
        ]);
        let state = Value::Array(vec![
            Value::Array(vec![app("d1"), app("d2")]),
            Value::Array(vec![widget, folder, app("p1")]),
            Value::Array(vec![app("p2")]),
        ]);

        let s = Summary::of(&state).unwrap();
        assert_eq!(s.dock, 2);
        assert_eq!(s.pages, vec![3, 1]);
        assert_eq!(s.apps, 7);
        assert_eq!(s.folders, 1);
        assert_eq!(s.folder_pages, 2);
        assert_eq!(s.folder_items, 3);
        assert_eq!(s.widgets, 1);
        assert_eq!(s.widget_sizes.get("medium"), Some(&1));
        assert_eq!(s.other, 0);
    }

    fn one_page(items: Vec<Value>) -> Summary {
        Summary::of(&Value::Array(vec![
            Value::Array(vec![]),
            Value::Array(items),
        ]))
        .unwrap()
    }

    fn s(v: &str) -> Value {
        Value::String(v.into())
    }

    fn empty_lists() -> Value {
        Value::Array(vec![])
    }

    #[test]
    fn icon_lists_alone_is_not_a_folder() {
        let widget = dict(&[
            ("elementType", s("widget")),
            ("iconType", s("custom")),
            ("gridSize", s("small")),
            ("iconLists", empty_lists()),
        ]);
        let stack = dict(&[
            ("iconType", s("custom")),
            ("gridSize", s("large")),
            (
                "elements",
                Value::Array(vec![dict(&[("widgetIdentifier", s("w"))])]),
            ),
            ("iconLists", empty_lists()),
        ]);
        let app = dict(&[
            ("bundleIdentifier", s("a")),
            ("displayIdentifier", s("a")),
            ("iconLists", empty_lists()),
        ]);
        let bare = dict(&[("iconLists", empty_lists())]);

        let sum = one_page(vec![widget, stack, app, bare]);
        assert_eq!(sum.folders, 0);
        assert_eq!(sum.widgets, 2);
        assert_eq!(sum.widget_sizes.get("small"), Some(&1));
        assert_eq!(sum.widget_sizes.get("large"), Some(&1));
        assert_eq!(sum.apps, 1);
        assert_eq!(sum.other, 1);
    }

    #[test]
    fn any_element_type_is_widget_like() {
        let predictions = dict(&[
            ("elementType", s("appPredictions")),
            ("bundleIdentifier", s("a")),
        ]);
        let sum = one_page(vec![predictions]);
        assert_eq!((sum.widgets, sum.apps), (1, 0));
    }

    #[test]
    fn legacy_icon_type_folder_is_a_folder() {
        let folder = dict(&[
            ("iconType", s("folder")),
            (
                "iconLists",
                Value::Array(vec![Value::Array(vec![s("legacy.app")])]),
            ),
        ]);
        let sum = one_page(vec![folder]);
        assert_eq!(sum.folders, 1);
        assert_eq!(sum.folder_pages, 1);
        assert_eq!(sum.folder_items, 1);
        assert_eq!(sum.apps, 1);
    }

    #[test]
    fn rejects_non_array_root() {
        assert!(Summary::of(&Value::Boolean(true)).is_err());
    }
}
