//! tidy engine: the side effects of an apply (O§1, O§7).
//!
//! This part holds the three local stores an apply needs, each a trait with an in-memory
//! implementation for tests and a file implementation:
//!
//! - [`Locks`]: one writer per phone. The file lock is an OS advisory lock, so a dead process
//!   holds nothing and staleness is never a guess (P27).
//! - [`Journals`]: one journal per apply, begun exclusively and appended and synced line by line
//!   ([`tidy_core::Record`]), so an apply cut short can be closed by reading the phone.
//! - [`PinLedger`]: the pin book of each phone (G12), replaced atomically. A corrupt book is an
//!   error, and the runner blocks writes on it.
//!
//! The runner that drives `tidy_core::step` over a device comes in the next PR.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions
)]

mod files;
mod mem;
mod store;

pub use files::FileStore;
pub use mem::MemStore;
pub use store::{ApplyId, BadApplyId, Journals, Locks, PinLedger, StoreError, WriteLock};
