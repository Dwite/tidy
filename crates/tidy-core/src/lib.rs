//! tidy core: the pure part. No tokio, no `std::fs`, no clock, no RNG (O§1).
//!
//! PR 1 holds ids, the raw reply wrapper, item classification and lenient decode. PR 2 adds
//! footprints, placement, the checked `Layout::new`, edit ops, undo and the editing
//! `Session`, which owns the only key allocator. PR 3 adds the canonical form, the fingerprint
//! and the readback comparator. PR 8 adds the read-only device port. PR 6 adds the inventory
//! decode, `validate`, `build_payload` and the wire encode. PR 7 adds the pure apply state
//! machine (`step`), the journal records and their recovery, and the pin book. PR 17 adds the
//! annotation model (`annot`): marks, hit-testing, the context for a chat, and a stored form.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions
)]

pub mod annot;
pub mod apply;
pub mod backup;
pub mod canon;
pub mod change;
pub mod compare;
pub mod decode;
pub mod device;
pub mod edit;
mod history;
pub mod id;
pub mod inventory;
pub mod item;
pub mod journal;
mod keys;
pub mod layout;
mod looks;
pub mod metrics;
pub mod nonempty;
pub mod offer;
pub mod payload;
pub mod pins;
pub mod place;
pub mod raw;
mod selfcheck;
mod session;
pub mod settle;
mod target;
#[cfg(test)]
mod testkit;
pub mod text;
mod transform;
pub mod untrusted;
pub mod validate;
pub mod wire;
pub mod written;

pub use annot::{
    Anchor, AnnotError, Annotation, AnnotationContext, AnnotationKind, Annotations, Author,
    ContextLimits, ContextScope, DiskError, Geometry, GeometryError, Gone, GridPt, GridRect, Hit,
    ItemRef, ItemRefError, Layer, LayerId, MarkId, Note, Orphan, ProposalId, Resolution, Resolved,
    Slot, Stroke, StrokeError, Surface, Tone,
};
pub use apply::{
    AbortReason, ApplyConfig, ApplyState, ConfigError, Effect, Event, FailKind, Identity, Lock,
    Looked, Mark, Outcome, PinChange, PinMark, PinStatus, Plan, Recovery, Seen, Sent, Storage,
    Write, step,
};
pub use backup::Backups;
pub use canon::{Canon, CanonKey, ElemKey, Fingerprint, KindTag, WidgetKey, canon, fingerprint};
pub use change::{
    Change, ChangeSet, Conflict, ConflictReason, ItemKind, Lost, Names, Part, ReplayRefused,
    Replayed, diff, replay,
};
pub use compare::{
    AddedApps, Mismatch, PitfallHint, ReadbackPolicy, Site, TargetHeld, Tolerance, Unproven,
    Unverifiable, Verdict, WriteFacts,
};
pub use decode::{DecodeError, DecodeNote, NoteKey, NoteSite, error_envelope, error_envelope_in};
pub use device::{
    BadUdid, Detail, Device, DeviceError, DeviceInfo, InventoryFault, Op, PngBytes, RawInventory,
    RawMetrics, Transport, Udid,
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
pub use journal::{
    ApplyId, BackupId, BadApplyId, BadBackupId, Decision, Ended, JournalError, Observed, Pending,
    PhoneRead, Readback, Record, WriteKind, append_point, begins_journal, closing, decode_journal,
    pending, reconcile, unended,
};
pub use layout::{
    DEVICE_MAX_PAGES, Grid, GridDigest, GridSource, Layout, LayoutError, MAX_PLACES, Page,
    PageLock, Pins, ReadOnly,
};
pub use looks::Looks;
pub use metrics::{METRICS_KEYS, MetricsError};
pub use nonempty::NonEmptyVec;
pub use offer::{Cause, Next, Offer, OfferEvent, OfferKey, OfferSource, OfferState, Refusal};
pub use payload::{BadPageUuid, PageUuid, PayloadError, WirePayload, build_payload};
pub use payload::{KeepRule, SelfCheckError};
pub use pins::{PagePins, PinBook, PinBookError};
pub use place::{FOOTPRINT, Footprints, PlaceError, place_page};
pub use raw::{ContentDigest, DecodeLimits, RawDict, RawError, RawMessage, RawReply};
pub use session::{Rebased, Session};
pub use settle::{SettlePolicy, SettleWindow, judge};
pub use text::PrivateText;
pub use untrusted::{Shown, shown};
pub use validate::{
    Rejection, Revealed, Source, Validated, Validator, Violation, Warning, WriteContext, validate,
};
pub use wire::{
    DatePrecision, FrameError, IgnoredHidden, PlistFormat, StateForm, WebItemRemoval, WireFlags,
    frame_set_icon_state, normalize_dates,
};
pub use wire::{WriteLimits, frame_within};
pub use written::Written;
