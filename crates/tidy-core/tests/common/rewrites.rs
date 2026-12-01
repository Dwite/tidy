//! What a write does to a widget-like item's two settings keys, per profile: the REWRITES
//! table (PR 11 round 5, finding 3). `payload_round5.rs` checks the sim against it key by key;
//! `payload_sim.rs` takes its expected readback from it. Neither reads the sim's quirk flags,
//! so a sim change on any row fails both.
#![allow(dead_code)]

use plist::{Dictionary, Value};

/// How the sim classes a widget-like item: a stack has an `elements` array.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Class {
    Single,
    Stack,
}

/// What a write does to one settings key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rewrite {
    /// Reads back with the value sent (its place among the keys may change).
    Kept,
    /// Reads back absent.
    Dropped,
    /// `userSelectedElementIdentifier` reads back as the `uniqueIdentifier` sent; without one,
    /// as the selection sent (`Kept`), or absent with no selection.
    FromUniqueElseKept,
    /// As `FromUniqueElseKept`, except a selection without `uniqueIdentifier` reads back as a
    /// new id the phone made (P12).
    FromUniqueElseNew,
}

/// The expected rewrite per (class, profile), for `uniqueIdentifier` and
/// `userSelectedElementIdentifier`. Every other key, top level and nested, reads back
/// byte-equal. `tidy-sim` `apply.rs` `parse_widget` and `device.rs` `icon_value` are the
/// source; a sim change on any row fails `payload_round5.rs`.
pub const REWRITES: [(Class, &str, Rewrite, Rewrite); 8] = [
    (
        Class::Single,
        "ios26_6",
        Rewrite::Dropped,
        Rewrite::FromUniqueElseNew,
    ),
    (
        Class::Single,
        "ios27_0",
        Rewrite::Dropped,
        Rewrite::FromUniqueElseNew,
    ),
    (
        Class::Single,
        "ios27_2",
        Rewrite::Dropped,
        Rewrite::FromUniqueElseNew,
    ),
    (
        Class::Single,
        "ideal",
        Rewrite::Dropped,
        Rewrite::FromUniqueElseKept,
    ),
    (Class::Stack, "ios26_6", Rewrite::Kept, Rewrite::Kept),
    (Class::Stack, "ios27_0", Rewrite::Kept, Rewrite::Dropped),
    (Class::Stack, "ios27_2", Rewrite::Kept, Rewrite::Dropped),
    (Class::Stack, "ideal", Rewrite::Kept, Rewrite::Kept),
];

pub const UNIQUE: &str = "uniqueIdentifier";
pub const SELECTED: &str = "userSelectedElementIdentifier";

/// The class of `item`, as the sim decides it.
pub fn class_of(item: &Dictionary) -> Class {
    if item.get("elements").and_then(Value::as_array).is_some() {
        Class::Stack
    } else {
        Class::Single
    }
}

/// The rules for `uniqueIdentifier` and `userSelectedElementIdentifier` of `class` on
/// `profile`. Panics when the table has no row.
pub fn rules(class: Class, profile: &str) -> (Rewrite, Rewrite) {
    let &(_, _, unique, selected) = REWRITES
        .iter()
        .find(|r| r.0 == class && r.1 == profile)
        .unwrap_or_else(|| panic!("no row for {class:?} on {profile}"));
    (unique, selected)
}

/// The `userSelectedElementIdentifier` a write reads back with.
#[derive(Debug, PartialEq)]
pub enum Want<'a> {
    Is(&'a str),
    /// A string the write did not carry.
    New,
}

/// The two settings keys `item`, as sent, reads back with on `profile`, per [`REWRITES`]:
/// `uniqueIdentifier` and `userSelectedElementIdentifier`, `None` for absent.
pub fn settings_back<'a>(
    item: &'a Dictionary,
    profile: &str,
) -> (Option<&'a str>, Option<Want<'a>>) {
    let (unique_rule, selected_rule) = rules(class_of(item), profile);
    let sent = |k: &str| item.get(k).and_then(Value::as_string);
    let unique = match unique_rule {
        Rewrite::Kept => sent(UNIQUE),
        _ => None,
    };
    let selected = match (selected_rule, sent(UNIQUE), sent(SELECTED)) {
        (Rewrite::Kept, _, sel) => sel.map(Want::Is),
        (Rewrite::Dropped, _, _) | (_, None, None) => None,
        (Rewrite::FromUniqueElseKept | Rewrite::FromUniqueElseNew, Some(u), _) => Some(Want::Is(u)),
        (Rewrite::FromUniqueElseKept, None, Some(sel)) => Some(Want::Is(sel)),
        (Rewrite::FromUniqueElseNew, None, Some(_)) => Some(Want::New),
    };
    (unique, selected)
}
