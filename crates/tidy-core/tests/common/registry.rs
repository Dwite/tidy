//! The type registry of a G17 canary: every public type of a crate's sources, read from the
//! source text, must be formatted by the canary or named with a reason it cannot print text of
//! the phone. A new public type fails the canary until one of the two is true.
//!
//! The source scan is plain text, line by line, on rustfmt-formatted code:
//!
//! - a public type is a `pub struct` or `pub enum` line, or the name a `private_text!` or
//!   `str_id!` call makes;
//! - a public alias is a `pub type` line: it needs its target's outermost type to be a type of
//!   the crate (checked as one), or a safe entry of its own;
//! - a macro that makes types is a `macro_rules!` whose body has a `struct` or `enum` line; only
//!   the two above are known, so any other fails the check;
//! - a raw variant is a variant of a public enum with a field of a raw type ([`RAW`]): a new one
//!   fails the check until the canary names it;
//! - a type has `Display` when it derives `thiserror::Error` or has an `impl ... Display for` line,
//!   and `Debug` when it derives `Debug` or has an `impl ... Debug for` line;
//! - an optional private field is a field `name: Option<P>` (or a tuple variant
//!   `Name(Option<P>)`) of a public type, for a private type `P`.
//!
//! The tidy-device canary uses this file too, and also checks the crate-private types with
//! `Debug` ([`Api::internal_debug`]).
//!
//! Known limits: items inside an inline `mod` block, types a macro from another crate makes, and
//! a raw type behind an alias are not seen.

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
    /// Every `pub type` alias, with the outermost type of its target.
    pub aliases: BTreeMap<String, String>,
    /// Every `macro_rules!` whose body makes a struct or an enum.
    pub type_macros: BTreeSet<String>,
    /// `Type::Variant`: every variant of a public enum with a field of a raw type.
    pub raw_variants: BTreeSet<String>,
    /// Every crate-private type with `Debug`.
    pub internal_debug: BTreeSet<String>,
}

/// The macros the scan reads the calls of.
const KNOWN_MACROS: [&str; 2] = ["private_text", "str_id"];

/// Types that hold text or bytes as given: a field of one may hold text of the phone.
const RAW: [&str; 7] = [
    "String",
    "OsString",
    "PathBuf",
    "Bytes",
    "Value",
    "Dictionary",
    "Vec<u8>",
];

/// Whether the type text `ty` holds a [`RAW`] type.
fn holds_raw(ty: &str) -> bool {
    let words: BTreeSet<&str> = ty
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .collect();
    let compact: String = ty.chars().filter(|c| !c.is_whitespace()).collect();
    RAW.iter().any(|r| {
        if r.contains('<') {
            compact.contains(r)
        } else {
            words.contains(r)
        }
    }) || compact.contains("[u8]")
}

/// Whether the attribute text `attrs` derives `name`.
fn derives(attrs: &str, name: &str) -> bool {
    attrs.split("#[derive(").skip(1).any(|list| {
        list.split(")]")
            .next()
            .unwrap_or_default()
            .split(',')
            .any(|d| {
                let d = d.trim();
                d == name || d.ends_with(&format!("::{name}"))
            })
    })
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

/// The type the `impl` line `t` implements `trait_name` for.
fn implemented(t: &str, trait_name: &str) -> Option<String> {
    ident(t.split(&format!("{trait_name} for ")).nth(1)?)
}

/// `(name, outermost type of the target)` of the alias line `rest`, after `pub type `.
fn alias(rest: &str) -> Option<(String, String)> {
    let target = rest.split_once('=')?.1.trim().trim_end_matches(';');
    if target.is_empty() {
        return None;
    }
    Some((ident(rest)?, outer(target)))
}

/// The type `line` opens at the top level of a file, when public: `(name, is an enum)`. Records
/// the type in `api`, and a crate-private one in `internal`.
fn open_type(
    api: &mut Api,
    internal: &mut BTreeSet<String>,
    attrs: &str,
    line: &str,
) -> Option<(String, bool)> {
    let (name, public) = opens(line)?;
    if !public {
        if derives(attrs, "Debug") {
            api.internal_debug.insert(name.clone());
        }
        internal.insert(name);
        return None;
    }
    api.types.insert(name.clone());
    if attrs.contains("thiserror::Error") {
        api.display.insert(name.clone());
    }
    Some((name, line.contains("enum ")))
}

/// The field of each `Option<P>` in `line`, for a private type `P`: its name, `0` in a tuple
/// variant, or `None` when the scan cannot name it.
fn optional_private(line: &str, private: &[&str]) -> Vec<Option<String>> {
    let mut out = Vec::new();
    for p in private {
        for (at, _) in line.match_indices(&format!("Option<{p}>")) {
            let before = line[..at].trim_end();
            out.push(if let Some(head) = before.strip_suffix(':') {
                head.rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .next()
                    .map(str::to_owned)
            } else {
                before.ends_with('(').then(|| "0".to_owned())
            });
        }
    }
    out
}

/// Scan the `.rs` files under `src`. `private` names the private types for
/// [`Api::optional_private`].
pub fn scan(src: &Path, private: &[&str]) -> Api {
    let mut files = Vec::new();
    sources(src, &mut files);
    files.sort();
    let mut api = Api::default();
    let mut impls_display = BTreeSet::new();
    let mut impls_debug = BTreeSet::new();
    let mut internal = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("a source file");
        let mut attrs = String::new();
        let mut macro_call = false;
        // The `macro_rules!` the scan is in: its name and indent.
        let mut macro_def: Option<(String, usize)> = None;
        // In an attribute rustfmt split over lines.
        let mut in_attr = false;
        // The public type the scan is in, if any, and its variant.
        let mut current: Option<(String, bool)> = None;
        let mut variant: Option<String> = None;
        for line in text.lines() {
            let t = line.trim();
            if t.is_empty() {
                attrs.clear();
                continue;
            }
            if let Some((name, at)) = &macro_def {
                if indent(line) == *at && t.starts_with('}') {
                    macro_def = None;
                } else if t.contains("struct ") || t.contains("enum ") {
                    api.type_macros.insert(name.clone());
                }
                continue;
            }
            if let Some(rest) = t.strip_prefix("macro_rules! ") {
                macro_def = ident(rest).map(|n| (n, indent(line)));
                continue;
            }
            if t.starts_with("impl") {
                impls_display.extend(implemented(t, "Display"));
                impls_debug.extend(implemented(t, "Debug"));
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
                in_attr = false;
                if let Some(rest) = t.strip_prefix("pub type ") {
                    let (name, target) = alias(rest)
                        .unwrap_or_else(|| panic!("{}: cannot read {line:?}", file.display()));
                    api.aliases.insert(name, target);
                }
                current = open_type(&mut api, &mut internal, &attrs, line);
                attrs.push_str(t);
                continue;
            }
            let Some((ty, is_enum)) = &current else {
                // A derive list rustfmt split over lines.
                attrs.push_str(t);
                continue;
            };
            let attr_line = in_attr || t.starts_with("#[");
            in_attr = attr_line && !t.ends_with(']');
            if attr_line || t.starts_with("//") {
                continue;
            }
            if *is_enum && indent(line) == 4 {
                variant = ident(t);
            }
            if *is_enum && let Some(v) = &variant {
                let ty_text = if indent(line) == 4 { &t[v.len()..] } else { t };
                if holds_raw(ty_text) {
                    api.raw_variants.insert(format!("{ty}::{v}"));
                }
            }
            let owner = match (&variant, is_enum) {
                (Some(v), true) => format!("{ty}::{v}"),
                _ => ty.clone(),
            };
            for field in optional_private(line, private) {
                let field = field.unwrap_or_else(|| {
                    panic!("{}: cannot name the field in {line:?}", file.display())
                });
                api.optional_private.insert(format!("{owner}.{field}"));
            }
        }
    }
    api.display
        .extend(impls_display.into_iter().filter(|n| api.types.contains(n)));
    api.internal_debug
        .extend(impls_debug.into_iter().filter(|n| internal.contains(n)));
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
    let unknown: Vec<&String> = api
        .type_macros
        .iter()
        .filter(|m| !KNOWN_MACROS.contains(&m.as_str()))
        .collect();
    assert!(
        unknown.is_empty(),
        "macros that make types the scan does not read: {unknown:?}. Teach `registry::scan` the \
         names their calls make"
    );
    for (name, why) in safe {
        assert!(
            api.types.contains(*name) || api.aliases.contains_key(*name),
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
    for (alias, target) in &api.aliases {
        if !safe_names.contains(alias.as_str()) && !api.types.contains(target) {
            missing.push(alias.as_str());
        }
    }
    assert!(
        missing.is_empty(),
        "public types (or aliases to a type of another crate) the canary neither formats nor \
         names as safe: {missing:?}. Format a value \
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

/// The variants of public enums with a field of a raw type are exactly `listed`, each with the
/// table entry that formats it or the reason it cannot hold text of the phone. A new raw variant
/// on a checked enum fails until it is named here.
pub fn check_raw_variants(api: &Api, listed: &[(&str, &str)]) {
    check_listed(&api.raw_variants, listed, "raw variants");
}

/// The crate-private types with `Debug` are exactly `listed`, each with the reason its `Debug`
/// cannot print text of the phone. No canary can format them, so a new one must be named here.
pub fn check_internal_debug(api: &Api, listed: &[(&str, &str)]) {
    check_listed(
        &api.internal_debug,
        listed,
        "crate-private types with Debug",
    );
}

fn check_listed(found: &BTreeSet<String>, listed: &[(&str, &str)], what: &str) {
    for (name, why) in listed {
        assert!(!why.is_empty(), "{name} is listed without a reason");
    }
    let named: BTreeSet<&str> = listed.iter().map(|(n, _)| *n).collect();
    assert_eq!(named.len(), listed.len(), "an entry is listed twice");
    let found: BTreeSet<&str> = found.iter().map(String::as_str).collect();
    let new: Vec<&&str> = found.difference(&named).collect();
    let gone: Vec<&&str> = named.difference(&found).collect();
    assert!(
        new.is_empty() && gone.is_empty(),
        "{what}: in the sources but not listed {new:?}; listed but not in the sources {gone:?}"
    );
}
