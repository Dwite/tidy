//! The backup port (O§7): where an apply keeps the exact reply it read before it writes.
//!
//! A port like [`Device`](crate::Device): core performs no I/O. The engine saves through it
//! before every send and loads from it for a Restore a human approved. A store never overwrites
//! a backup: each save gets a new [`BackupId`]. `tidy-device` keeps backups in private files
//! (Unix); the engine's tests use a store in memory.

use std::time::SystemTime;

use crate::device::Udid;
use crate::journal::BackupId;
use crate::raw::RawReply;

/// Backups of icon-state replies, per phone.
pub trait Backups: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    /// Keep the exact bytes of `reply`, read from `udid` at `at`, under a new id.
    fn save(&self, udid: &Udid, reply: &RawReply, at: SystemTime) -> Result<BackupId, Self::Error>;

    /// The reply saved as `id` for `udid`.
    fn load(&self, udid: &Udid, id: &BackupId) -> Result<RawReply, Self::Error>;
}
