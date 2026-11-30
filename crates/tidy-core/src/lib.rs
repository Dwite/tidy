//! tidy core: the pure part. No tokio, no `std::fs`, no clock, no RNG (O§1).
//!
//! PR 1 holds ids, the raw reply wrapper, item classification and lenient decode. PR 2 adds
//! footprints, placement, the checked `Layout::new`, edit ops, undo and the editing
//! `Session`, which owns the only key allocator. PR 3 adds the canonical form, the fingerprint
//! and the readback comparator. PR 8 adds the read-only device port.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions
)]

pub mod canon;
pub mod change;
pub mod compare;
pub mod decode;
pub mod device;
pub mod edit;
mod history;
pub mod id;
pub mod item;
mod keys;
pub mod layout;
mod looks;
pub mod nonempty;
pub mod place;
pub mod raw;
mod session;
mod target;
#[cfg(test)]
mod testkit;
mod transform;

pub use canon::{Canon, CanonKey, ElemKey, Fingerprint, KindTag, WidgetKey, canon, fingerprint};
pub use change::{
    Change, ChangeSet, Conflict, ConflictReason, ItemKind, Lost, Names, Part, ReplayRefused,
    Replayed, diff, replay,
};
pub use compare::{
    AddedApps, Mismatch, PitfallHint, ReadbackPolicy, Site, TargetHeld, Tolerance, Unproven,
    Unverifiable, Verdict, WriteFacts,
};
pub use decode::{DecodeError, DecodeNote, NoteSite, error_envelope, error_envelope_in};
pub use device::{
    BadUdid, Detail, Device, DeviceError, DeviceInfo, InventoryFault, Op, RawInventory, RawMetrics,
    Transport, Udid,
};
pub use edit::{Container, ContainerKind, EditError, Place};
pub use history::UNDO_DEPTH;
pub use id::{
    AnonId, BundleId, Cell, DisplayId, EmptyId, FolderKey, ItemId, KeyKind, KeysExhausted, PageKey,
};
pub use item::{
    DockTile, Folder, FolderName, FolderPage, Icon, IconKind, Opaque, Shape, Tile, Widget,
    WidgetBody, WidgetSize,
};
pub use layout::{
    Grid, GridSource, Layout, LayoutError, MAX_PLACES, Page, PageLock, Pins, ReadOnly,
};
pub use looks::Looks;
pub use nonempty::NonEmptyVec;
pub use place::{FOOTPRINT, Footprints, PlaceError, place_page};
pub use raw::{DecodeLimits, RawDict, RawError, RawMessage, RawReply};
pub use session::Session;
