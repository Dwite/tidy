//! tidy core: the pure part. No tokio, no `std::fs`, no clock, no RNG (O§1).
//!
//! PR 1 holds ids, the raw reply wrapper, item classification and lenient decode. PR 8 adds the read-only
//! device port.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions
)]

pub mod decode;
pub mod device;
pub mod id;
pub mod item;
mod keys;
pub mod layout;
pub mod nonempty;
pub mod raw;

pub use decode::{DecodeError, DecodeNote, NoteSite, decode, error_envelope};
pub use device::{
    BadUdid, Device, DeviceError, DeviceInfo, InventoryFault, Op, RawInventory, RawMetrics,
    Transport, Udid,
};
pub use id::{AnonId, BundleId, Cell, DisplayId, EmptyId, FolderKey, ItemId, KeyAlloc, PageKey};
pub use item::{
    DockTile, Folder, FolderName, FolderPage, Icon, IconKind, Opaque, Shape, Tile, Widget,
    WidgetBody, WidgetSize,
};
pub use layout::{Grid, GridSource, Layout, Page, PageLock, Pins, ReadOnly};
pub use nonempty::NonEmptyVec;
pub use raw::{DecodeLimits, RawDict, RawError, RawReply};
