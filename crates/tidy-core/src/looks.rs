//! [`Looks`]: every answer one phone gave, in order, shared by the device and the sessions on
//! it (O§6).
//!
//! A [`TargetHeld`](crate::TargetHeld) proof says the phone held the draft at the last look.
//! The app can see the phone outside a [`Session`](crate::Session): a read whose reply it never
//! hands in, an error envelope, a transport error after the request went out. Each one may show
//! another state, so each one voids every earlier proof. The device records them here, in one
//! place, and a session made with the same `Looks` checks them:
//!
//! - [`Session::compare_readback`](crate::Session::compare_readback) judges only the reply of
//!   the last look, and its proof names that look;
//! - [`Session::readback_after_apply`](crate::Session::readback_after_apply) takes the reply only
//!   while that look is still the last.
//!
//! Recording a look is always safe: at worst it voids a proof, and the app reads again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use sha2::{Digest, Sha256};

use crate::device::Udid;
use crate::raw::RawReply;

/// The answers of one phone, in order. Clones share one record. See the module docs.
#[derive(Clone, Debug, Default)]
pub struct Looks(Arc<Mutex<Last>>);

#[derive(Debug, Default)]
struct Last {
    /// How many looks there were. Goes up by one on each and never goes down.
    count: u64,
    /// SHA-256 of the reply of the last look, when it was a reply a session can judge.
    reply: Option<[u8; 32]>,
}

impl Looks {
    /// A record no phone shares: for a session on replies that come from no device (tests,
    /// fixtures, a backup).
    pub fn new() -> Self {
        Self::default()
    }

    /// The record of the phone `udid`, one per phone in this process. Every device for the
    /// phone records into it, also one made again after the connection dropped, so an answer
    /// to any of them voids the proofs of every session on the phone. UDIDs compare without
    /// case, as [`Udid::same_device`] does.
    pub fn of_phone(udid: &Udid) -> Self {
        static PHONES: OnceLock<Mutex<HashMap<String, Looks>>> = OnceLock::new();
        let mut phones = PHONES
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        phones
            .entry(udid.as_str().to_ascii_lowercase())
            .or_default()
            .clone()
    }

    /// A request may have reached the phone, or the phone gave an answer no session judges: an
    /// error envelope, a transport error or a timeout once the request went out, another
    /// service's reply. Every earlier proof is void, and no reply is the last look until the
    /// next [`Looks::saw`].
    pub fn saw_other(&self) {
        let mut last = self.lock();
        last.count += 1;
        last.reply = None;
    }

    /// The phone answered with `reply`. Every earlier proof is void, and `reply` is the last look.
    ///
    /// Only the device calls this, with the bytes it just read: a reply recorded here is what a
    /// session takes as the phone's state now.
    pub fn saw(&self, reply: &RawReply) {
        let digest = digest(reply);
        let mut last = self.lock();
        last.count += 1;
        last.reply = Some(digest);
    }

    /// The number of the last look when `reply` is its reply, else `None`: the phone answered
    /// since `reply`, so it may not be what the phone holds. The number goes up with every
    /// answer, so the same number later means no answer came in between.
    pub fn look_of(&self, reply: &RawReply) -> Option<u64> {
        self.last_is(&digest(reply))
    }

    /// The number of the last look when `digest` is its reply, else `None`.
    pub(crate) fn last_is(&self, digest: &[u8; 32]) -> Option<u64> {
        let last = self.lock();
        (last.reply.as_ref() == Some(digest)).then_some(last.count)
    }

    /// A panic while the lock was held cannot leave `Last` half written: each update is two
    /// plain stores. The record stays usable.
    fn lock(&self) -> MutexGuard<'_, Last> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// SHA-256 of the reply bytes.
pub(crate) fn digest(reply: &RawReply) -> [u8; 32] {
    Sha256::digest(reply.bytes()).into()
}
