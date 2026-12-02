//! Which parts of the Demo phone's state ([`Written`]) changed between two states of the sim.
//!
//! Every field of the sim's state is matched here by name, with no `..`: a field the sim adds
//! does not compile until it names its part. The Demo phone uses it to record what each send
//! changed, so a test can check that every part a send changed is one a read shows or one the
//! sheet named before the click.

use std::collections::BTreeSet;

use tidy_core::Written;
use tidy_sim::SbState;
use tidy_sim::model::{Footprint, Icon, IconKind, Page, Slot, Widget};

/// A field of the sim that changed and that no part of a send covers: a send is not meant to
/// change it (the phone's identity, its grid, its installed apps).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Unwritten(pub &'static str);

/// The parts of the phone that differ between `before` and `after`, and the fields that differ
/// and belong to no part.
#[must_use]
pub fn changed(before: &SbState, after: &SbState) -> (BTreeSet<Written>, BTreeSet<Unwritten>) {
    let SbState {
        udid,
        device_name,
        model,
        ios_version,
        grid,
        dock,
        pages,
        apps,
        web_items,
        unreported_web,
        // The sim's counter for the ids it makes: bookkeeping of the fake, not the phone's
        // state. The ids it makes are compared where they land (page ids, widget ids).
        next_id: _,
    } = after;
    let mut parts = BTreeSet::new();
    let mut other = BTreeSet::new();
    let mut not_written = |same: bool, name: &'static str| {
        if !same {
            other.insert(Unwritten(name));
        }
    };
    not_written(*udid == before.udid, "udid");
    not_written(*device_name == before.device_name, "device_name");
    not_written(*model == before.model, "model");
    not_written(*ios_version == before.ios_version, "ios_version");
    not_written(*grid == before.grid, "grid");
    not_written(*apps == before.apps, "apps");
    icons(&before.dock, dock, &mut parts);
    if pages.len() != before.pages.len() {
        parts.insert(Written::Items);
    }
    for (a, b) in before.pages.iter().zip(pages) {
        page(a, b, &mut parts);
    }
    // The web items the phone knows, on the screen or not. They move between these lists only
    // when a web item goes on or off the screen, which the read's list shows. A change with the
    // screen the same is one no read shows and no part names.
    let screen = parts.contains(&Written::Items);
    not_written(screen || *web_items == before.web_items, "web_items");
    not_written(
        screen || *unreported_web == before.unreported_web,
        "unreported_web",
    );
    (parts, other)
}

fn page(a: &Page, b: &Page, parts: &mut BTreeSet<Written>) {
    let Page {
        id,
        slots,
        pins,
        hidden,
    } = b;
    if *hidden != a.hidden {
        parts.insert(Written::HiddenPages);
    }
    // Page ids carry the pins (`listUniqueIdentifiers` keys `listMetadata`).
    if *id != a.id || *pins != a.pins {
        parts.insert(Written::Cells);
    }
    if slots.len() != a.slots.len() {
        parts.insert(Written::Items);
    }
    for (x, y) in a.slots.iter().zip(slots) {
        let Slot { cell, icon: i } = y;
        if *cell != x.cell {
            parts.insert(Written::Cells);
        }
        self::icon(&x.icon, i, parts);
    }
}

fn icons(a: &[Icon], b: &[Icon], parts: &mut BTreeSet<Written>) {
    if a.len() != b.len() {
        parts.insert(Written::Items);
    }
    for (x, y) in a.iter().zip(b) {
        icon(x, y, parts);
    }
}

fn icon(a: &Icon, b: &Icon, parts: &mut BTreeSet<Written>) {
    let Icon { id, kind, raw } = b;
    if *id != a.id {
        parts.insert(Written::Items);
    }
    for key in raw.keys().chain(a.raw.keys()) {
        if raw.get(key) != a.raw.get(key) {
            parts.insert(if key == "iconModDate" {
                Written::IconDates
            } else {
                Written::Items
            });
        }
    }
    match (&a.kind, kind) {
        (IconKind::Folder(x), IconKind::Folder(y)) => {
            if x.len() != y.len() {
                parts.insert(Written::Items);
            }
            for (p, q) in x.iter().zip(y) {
                icons(p, q, parts);
            }
        }
        (IconKind::Widget(x), IconKind::Widget(y)) => {
            let Widget {
                footprint,
                stack,
                uid,
                chosen,
            } = y;
            // The cells the widget takes, from its `gridSize`, which `raw` holds and a read
            // shows. Named field by field: a field added here needs its part.
            let Footprint { w, h } = *footprint;
            if (w, h) != (x.footprint.w, x.footprint.h) || *stack != x.stack || *uid != x.uid {
                parts.insert(Written::Items);
            }
            if *chosen != x.chosen {
                parts.insert(Written::StackChoice);
            }
        }
        (x, y) if x == y => {}
        _ => {
            parts.insert(Written::Items);
        }
    }
}
