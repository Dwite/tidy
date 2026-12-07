//! tidy engine: the side effects of an apply (O§1, O§7).
//!
//! `apply` runs one approved write: it drives the pure `tidy_core::step` over a
//! `WriteDevice` and the stores, and [`recover`] closes an apply a crash cut short. Backups go
//! through the core port `tidy_core::Backups` (files in `tidy-device`, [`MemBackups`] here).
//!
//! The three local stores, each a trait with an in-memory implementation for tests and a file
//! implementation:
//!
//! - [`Locks`]: one writer per phone. The file lock is an OS advisory lock, so a dead process
//!   holds nothing and staleness is never a guess (P27).
//! - [`Journals`]: one journal per apply, begun exclusively and appended and synced line by line
//!   ([`tidy_core::Record`]), so an apply cut short can be closed by reading the phone.
//! - [`PinLedger`]: the pin book of each phone (G12), replaced atomically. A corrupt book is an
//!   error, and the runner blocks writes on it.
//!
//! The [`tools`] layer (O§9) is the one surface of the CLI, MCP, chat and the app:
//! [`ModelTools`] for a model, which reads, plans and files requests in an [`ApprovalQueue`],
//! and `HumanTools` for a person, which approves and writes. The feature `human-gate` holds
//! everything that can lead to a send: `HumanTools`, `Approval::of`, `apply`, `restore`,
//! `keep_current`, and the write port `WriteDevice` with its `SendError`. Model surfaces build
//! without it.
//!
//! No real phone takes a write yet: `tidy-device` does not implement `WriteDevice`. The first
//! real write is a later PR and needs the user's approval.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions,
    // Trait impls of `async fn` that have nothing to await (in-memory fakes).
    clippy::unused_async_trait_impl
)]

mod files;
mod mem;
mod port;
mod run;
mod store;
pub mod tools;

pub use files::FileStore;
pub use mem::MemStore;
pub use port::{MemBackups, NoBackup};
#[cfg(feature = "human-gate")]
pub use port::{SendError, WriteDevice};
pub use run::{
    ApplyRequest, Approval, Host, RecoverError, Recovered, Report, RestoreOffer, RestoreRequest,
    Stopped, Stores, recover,
};
#[cfg(feature = "human-gate")]
pub use run::{apply, keep_current, restore};
pub use store::{
    ApplyId, BadApplyId, JournalReader, Journals, Locks, PinLedger, StoreError, WriteLock,
};
pub use tools::{
    AnnotationSource, ApprovalQueue, ApprovalVia, ModelTools, ToolEffect, ToolError, ToolSpec,
};
#[cfg(feature = "human-gate")]
pub use tools::{ApplyError, Grant, HumanTools, WriteSettings};
