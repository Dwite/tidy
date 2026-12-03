//! The write half of a device, and a backup store in memory.
//!
//! `WriteDevice` lives here, not in the core device port: `tidy-device` stays read-only until
//! the first real write (plan PR 10) is approved. Only the sim-backed test devices implement it.
//! It and [`SendError`] exist only with the feature `human-gate` (O§9): a model surface cannot
//! name the send, so it cannot call it on any device that has one.

use std::collections::BTreeMap;
#[cfg(feature = "human-gate")]
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(feature = "human-gate")]
use std::time::Duration;
use std::time::SystemTime;

#[cfg(feature = "human-gate")]
use bytes::Bytes;
use tidy_core::{BackupId, Backups, RawReply, Udid};
#[cfg(feature = "human-gate")]
use tidy_core::{Device, DeviceError};

/// What became of a send that failed.
#[cfg(feature = "human-gate")]
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// The connection never opened. Nothing left the host.
    #[error("not sent: {0}")]
    NotSent(DeviceError),
    /// The request may have reached the phone.
    #[error("send outcome unknown: {0}")]
    Uncertain(DeviceError),
}

#[cfg(feature = "human-gate")]
/// A device that can write the icon state. Each send uses its own connection and closes it
/// (P21, P22).
pub trait WriteDevice: Device {
    /// Send the framed request once, wait up to `reply_wait` for any bytes, close. The bytes are
    /// kept for research, never trusted (C5).
    fn send_icon_state(
        &self,
        framed: &Bytes,
        reply_wait: Duration,
    ) -> impl Future<Output = Result<Option<Bytes>, SendError>> + Send;

    /// Reconnect after a send (a Wi-Fi tunnel may have dropped, P23) and report the UDID.
    fn reopen(&self) -> impl Future<Output = Result<Udid, DeviceError>> + Send;
}

/// The backup store has no such backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("no such backup")]
pub struct NoBackup;

/// Backups in memory, for tests. Clones share one store. Ids count up per phone, as the file
/// store's names do, and are never reused.
/// `Debug` shows the count only: the keys name phones.
#[derive(Clone, Default)]
pub struct MemBackups(Arc<Mutex<BTreeMap<(String, BackupId), RawReply>>>);

impl std::fmt::Debug for MemBackups {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MemBackups {{ backups: {} }}", self.len())
    }
}

impl MemBackups {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many backups the store holds.
    pub fn len(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Backups for MemBackups {
    type Error = NoBackup;

    fn save(&self, udid: &Udid, reply: &RawReply, _at: SystemTime) -> Result<BackupId, NoBackup> {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let phone = udid.as_str().to_ascii_lowercase();
        let n = all.keys().filter(|(p, _)| *p == phone).count() + 1;
        let id = BackupId::parse(&format!("backup-{n}")).map_err(|_| NoBackup)?;
        all.insert((phone, id.clone()), reply.clone());
        Ok(id)
    }

    fn load(&self, udid: &Udid, id: &BackupId) -> Result<RawReply, NoBackup> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(udid.as_str().to_ascii_lowercase(), id.clone()))
            .cloned()
            .ok_or(NoBackup)
    }
}
