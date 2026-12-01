//! The type registry of a G17 canary: every public type of a crate's sources, read from the
//! source text, must be formatted by the canary or named with a reason it cannot print text of
//! the phone. A new public type fails the canary until one of the two is true.
//!
//! The source scan is plain text, line by line, on rustfmt-formatted code:
//!
//! - a public type is a `pub struct` or `pub enum` line, or the name a `private_text!` or
//!   `str_id!` call makes;
//! - a type has `Display` when it derives `thiserror::Error` or has an `impl ... Display for` line;
//! - an optional private field is a field `name: Option<P>` (or a tuple variant
//!   `Name(Option<P>)`) of a public type, for a private type `P`.
//!
//! The tidy-device canary uses this file too.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// What the scan found in one crate's `src`.
#[derive(Debug, Default)]
pub struct Api {
    /// Every public struct and enum, and every private-text type.
    pub types: BTreeSet<String>,
    /// The ones of [`Api::types`] that have `Display`.
    pub display: BTreeSet<String>,
    /// The types the private-text macros make.
    pub private_text: BTreeSet<String>,
    /// `Type.field`, `Type::Variant.field` or `Type::Variant.0`: every field of a public type
    /// that is an `Option` of a private type.
    pub optional_private: BTreeSet<String>,
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("a source directory") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn ident(s: &str) -> Option<String> {
    let id: String = s
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    (!id.is_empty()).then_some(id)
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The type a line opens at the top level of a file: `(name, public)`.
fn opens(line: &str) -> Option<(String, bool)> {
    let t = line.trim_start();
    for (prefix, public) in [
        ("pub struct ", true),
        ("pub enum ", true),
        ("pub(crate) struct ", false),
        ("pub(crate) enum ", false),
        ("struct ", false),
        ("enum ", false),
    ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            return ident(rest).map(|n| (n, public));
        }
    }
    None
}

/// Scan the `.rs` files under `src`. `private` names the private types for
/// [`Api::optional_private`].
pub fn scan(src: &Path, private: &[&str]) -> Api {
    let mut files = Vec::new();
    sources(src, &mut files);
    files.sort();
    let mut api = Api::default();
    let mut impls_display = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("a source file");
        let mut attrs = String::new();
        let mut macro_call = false;
        // The public type the scan is in, if any, and its variant.
        let mut current: Option<(String, bool)> = None;
        let mut variant: Option<String> = None;
        for line in text.lines() {
            let t = line.trim();
            if t.is_empty() {
                attrs.clear();
                continue;
            }
            if t.starts_with("impl")
                && let Some(rest) = t.split("Display for ").nth(1)
            {
                impls_display.extend(ident(rest));
            }
            if t.ends_with("private_text! {") || t == "str_id! {" {
                macro_call = true;
                continue;
            }
            if macro_call && !t.starts_with("///") && !t.starts_with("#[") && !t.starts_with("$(") {
                macro_call = false;
                if let Some(name) = ident(t) {
                    api.types.insert(name.clone());
                    api.display.insert(name.clone());
                    api.private_text.insert(name);
                }
                continue;
            }
            if indent(line) == 0 {
                variant = None;
                current = None;
                if let Some((name, public)) = opens(line) {
                    let is_enum = t.contains("enum ");
                    if public {
                        api.types.insert(name.clone());
                        if attrs.contains("thiserror::Error") {
                            api.display.insert(name.clone());
                        }
                        current = Some((name, is_enum));
                    }
                }
                attrs.push_str(t);
                continue;
            }
            let Some((ty, is_enum)) = &current else {
                // A derive list rustfmt split over lines.
                attrs.push_str(t);
                continue;
            };
            if *is_enum && indent(line) == 4 && !t.starts_with("//") && !t.starts_with("#[") {
                variant = ident(t);
            }
            let owner = match (&variant, is_enum) {
                (Some(v), true) => format!("{ty}::{v}"),
                _ => ty.clone(),
            };
            for p in private {
                let opt = format!("Option<{p}>");
                for (at, _) in line.match_indices(&opt) {
                    let before = line[..at].trim_end();
                    let field = if let Some(head) = before.strip_suffix(':') {
                        head.rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                            .next()
                            .unwrap_or_default()
                            .to_owned()
                    } else if before.ends_with('(') {
                        "0".to_owned()
                    } else {
                        panic!("{}: cannot name the field in {line:?}", file.display());
                    };
                    api.optional_private.insert(format!("{owner}.{field}"));
                }
            }
        }
    }
    api.display
        .extend(impls_display.into_iter().filter(|n| api.types.contains(n)));
    api
}

/// The outermost type of a `std::any::type_name`: the last path segment before any generics.
pub fn outer(type_name: &str) -> String {
    let head = type_name.split('<').next().unwrap_or(type_name);
    head.rsplit("::").next().unwrap_or(head).to_owned()
}

/// Every public type of `api` is formatted (a row whose outermost type it is) or in `safe`, never
/// both. A formatted type with `Display` has a `{}` row. Every private-text type and every type in
/// `direct` has rows for `{:?}`, `{:#?}` and, when it has `Display`, `{}`.
///
/// `rows` are `(outermost type, format)`.
pub fn check(api: &Api, rows: &[(String, &'static str)], safe: &[(&str, &str)], direct: &[&str]) {
    let mut formats: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (ty, format) in rows {
        formats.entry(ty.as_str()).or_default().insert(format);
    }
    let safe_names: BTreeSet<&str> = safe.iter().map(|(n, _)| *n).collect();
    assert_eq!(
        safe_names.len(),
        safe.len(),
        "a type is in the safe list twice"
    );
    for (name, why) in safe {
        assert!(
            api.types.contains(*name),
            "{name} is in the safe list but not in the sources"
        );
        assert!(
            !why.is_empty(),
            "{name} is in the safe list without a reason"
        );
        assert!(
            !formats.contains_key(name),
            "{name} is formatted by the canary and in the safe list: drop the safe entry"
        );
    }
    let mut missing = Vec::new();
    for ty in &api.types {
        if !formats.contains_key(ty.as_str()) && !safe_names.contains(ty.as_str()) {
            missing.push(ty.as_str());
        }
    }
    assert!(
        missing.is_empty(),
        "public types the canary neither formats nor names as safe: {missing:?}. Format a value \
         of each with the canary, or add it to the safe list with the reason it cannot print \
         text of the phone"
    );
    let must_be_direct = api
        .private_text
        .iter()
        .map(String::as_str)
        .chain(direct.iter().copied());
    for ty in must_be_direct {
        assert!(formats.contains_key(ty), "{ty} has no row of its own");
    }
    for (ty, seen) in &formats {
        if !api.types.contains(*ty) {
            continue;
        }
        let mut want = BTreeSet::from(["{:?}", "{:#?}"]);
        if api.display.contains(*ty) {
            want.insert("{}");
        }
        assert_eq!(
            seen, &want,
            "{ty}: formats the canary uses, against what the type has"
        );
    }
}
