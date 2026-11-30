//! tidy core: the pure part. No tokio, no `std::fs`, no clock, no RNG (O§1).
//!
//! PR 1 holds ids, the raw reply wrapper, item classification and lenient decode. PR 2 adds
//! footprints, placement, the checked `Layout::new`, edit ops, undo and the editing
//! `Session`, which owns the only key allocator. PR 8 adds the read-only device port. PR 6 adds the
//! inventory decode, `validate`, `build_payload` and the wire encode.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions
)]

pub mod decode;
pub mod device;
pub mod edit;
mod history;
pub mod id;
pub mod inventory;
pub mod item;
mod keys;
pub mod layout;
pub mod nonempty;
pub mod payload;
pub mod place;
mod plistdate;
pub mod raw;
mod selfcheck;
mod session;
#[cfg(test)]
mod testkit;
pub mod untrusted;
pub mod validate;
pub mod wire;

pub use decode::{DecodeError, DecodeNote, NoteSite, error_envelope};
pub use device::{
    BadUdid, Detail, Device, DeviceError, DeviceInfo, InventoryFault, Op, RawInventory, RawMetrics,
    Transport, Udid,
};
pub use edit::{Container, ContainerKind, EditError, Place};
pub use history::UNDO_DEPTH;
pub use id::{
    AnonId, BundleId, Cell, DisplayId, EmptyId, FolderKey, ItemId, KeyKind, KeysExhausted, PageKey,
};
pub use inventory::{
    AppType, HelperList, InstalledApp, Inventory, InventoryError, InventoryStamp, decode_inventory,
};
pub use item::{
    DockTile, Folder, FolderName, FolderPage, Icon, IconKind, Opaque, Shape, Tile, Widget,
    WidgetBody, WidgetSize,
};
pub use layout::{
    DEVICE_MAX_PAGES, Grid, GridSource, Layout, LayoutError, Page, PageLock, Pins, ReadOnly,
};
pub use nonempty::NonEmptyVec;
pub use payload::{BadPageUuid, PageUuid, PayloadError, WirePayload, build_payload};
pub use payload::{KeepRule, SelfCheckError};
pub use place::{FOOTPRINT, Footprints, PlaceError, place_page};
pub use raw::{DecodeLimits, RawDict, RawError, RawReply};
pub use session::Session;
pub use untrusted::{Shown, shown};
pub use validate::{
    Rejection, Source, Validated, Validator, Violation, Warning, WriteContext, validate,
};
pub use wire::{
    DatePrecision, FrameError, IgnoredHidden, PlistFormat, StateForm, WebItemRemoval, WireFlags,
    frame_set_icon_state, normalize_dates,
};
pub use wire::{WriteLimits, frame_within};
