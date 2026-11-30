//! tidy core: the pure part. No tokio, no `std::fs`, no clock, no RNG (O§1).
//!
//! PR 1 holds ids, the raw reply wrapper, item classification and lenient decode. PR 2 adds
//! footprints, placement, the checked `Layout::new`, edit ops and undo.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions
)]

pub mod decode;
pub mod edit;
pub mod history;
pub mod id;
pub mod item;
mod keys;
pub mod layout;
pub mod nonempty;
pub mod place;
pub mod raw;
#[cfg(test)]
mod testkit;

pub use decode::{DecodeError, DecodeNote, NoteSite, decode, error_envelope};
pub use edit::{Container, ContainerKind, EditError, Place};
pub use history::{History, UNDO_DEPTH};
pub use id::{AnonId, BundleId, Cell, DisplayId, EmptyId, FolderKey, ItemId, KeyAlloc, PageKey};
pub use item::{
    DockTile, Folder, FolderName, FolderPage, Icon, IconKind, Opaque, Shape, Tile, Widget,
    WidgetBody, WidgetSize,
};
pub use layout::{Grid, GridSource, Layout, LayoutError, Page, PageLock, Pins, ReadOnly};
pub use nonempty::NonEmptyVec;
pub use place::{FOOTPRINT, Footprints, PlaceError, place_page};
pub use raw::{DecodeLimits, RawDict, RawError, RawReply};
