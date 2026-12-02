//! The human side of the tools (feature `human-gate`): approve or deny a request, run the write,
//! Restore, keep.
//!
//! Approving binds what the request bound. It reads the phone again: another phone, another grid
//! or other content than the request's base is refused and the request goes `stale`, never
//! re-planned on the new state. The ops are planned again on that fresh read, and the draft must
//! be the one the model's proposal showed. Only then is an [`Approval`] minted, in this process,
//! for this phone, this draft and this base. The runner checks all three again at its look and
//! right before the send.

use std::sync::Arc;
use std::time::Duration;

use tidy_core::{ApplyConfig, Backups, HelperList, ReadbackPolicy, Session, WireFlags};

use super::error::ToolError;
use super::queue::QueueEvent;
use super::view::{ApprovalVia, RequestId, RequestView};
use super::{ModelTools, plan};
use crate::port::WriteDevice;
use crate::run::{
    ApplyRequest, Approval, DraftDigest, Host, RecoverError, Report, RestoreOffer, RestoreRequest,
    Stopped, Stores,
};
use crate::store::{ApplyId, Journals, Locks, PinLedger};

/// How tidy writes: the settings of every apply and Restore the human tools run.
#[derive(Clone, Default)]
pub struct WriteSettings {
    pub flags: WireFlags,
    pub policy: ReadbackPolicy,
    pub helpers: HelperList,
    pub config: ApplyConfig,
    /// How long a send waits for reply bytes (C5).
    pub reply_wait: Duration,
}

/// A request a human approved: the session planned on the fresh read and the approval of its
/// draft. [`HumanTools::apply`] consumes it. Not `Clone`: one approval, one write.
pub struct Grant {
    request: RequestId,
    session: Box<Session>,
    approval: Approval,
}

impl std::fmt::Debug for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grant")
            .field("request", &self.request)
            .field("approval", &self.approval)
            .finish_non_exhaustive()
    }
}

impl Grant {
    pub fn request(&self) -> &RequestId {
        &self.request
    }

    /// The session the write sends the draft of.
    pub fn session(&self) -> &Session {
        &self.session
    }
}

/// Why [`HumanTools::apply`] ran no write.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    /// The approval was not used within the queue's time ([`ApprovalQueue::new`](super::ApprovalQueue::new)).
    #[error("the approval expired")]
    Expired,
    /// The request is not approved any more (it expired, say).
    #[error(transparent)]
    Tool(#[from] ToolError),
    /// The write stopped as a crash would ([`Host::stop_after`]).
    #[error("stopped after {} effects", .0.effects)]
    Stopped(Stopped),
}

/// Everything in [`ModelTools`], plus the decisions only a human makes. See the module docs.
pub struct HumanTools<D, B, S> {
    model: ModelTools<D>,
    backups: B,
    store: Arc<S>,
    settings: WriteSettings,
}

impl<D, B, S> std::fmt::Debug for HumanTools<D, B, S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HumanTools")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// What a write's outcome is called in a `done` request.
fn outcome_word(o: &tidy_core::Outcome) -> &'static str {
    use tidy_core::Outcome as O;
    match o {
        O::Verified { .. } => "verified",
        O::AlreadyApplied => "already_applied",
        O::NotApplied => "not_applied",
        O::Restored { .. } => "restored",
        O::Failed(_) => "failed",
        O::Aborted(_) => "aborted",
    }
}

impl<D, B, S> HumanTools<D, B, S>
where
    D: WriteDevice + 'static,
    B: Backups,
    S: Locks + Journals + PinLedger + 'static,
{
    /// Human tools on `dev`, with `backups`, the lock, journals and pin book in `store`, and
    /// `queue` shared with the model side ([`HumanTools::model`]).
    pub fn new(
        dev: Arc<D>,
        backups: B,
        store: Arc<S>,
        queue: super::ApprovalQueue,
        settings: WriteSettings,
    ) -> Self {
        let journals: Arc<dyn Journals> = store.clone();
        Self {
            model: ModelTools::new(dev, journals, queue),
            backups,
            store,
            settings,
        }
    }

    /// The model side of these tools, on the same phone and queue: hand this to chat.
    pub fn model(&self) -> &ModelTools<D> {
        &self.model
    }

    fn stores(&self) -> Stores<'_, B> {
        Stores::new(&self.backups, &*self.store)
    }

    /// Every request, oldest first: what the approval sheet shows.
    pub fn requests(&self) -> Vec<RequestView> {
        self.model.queue().list()
    }

    /// The human approves request `id`. Reads the phone; refuses another phone
    /// ([`ToolError::OtherPhone`]) and a phone that holds anything but the request's base
    /// ([`ToolError::Stale`], and the request goes `stale`). Plans the ops again on that read and
    /// refuses a draft that is not the proposal's. The returned [`Grant`] runs the write.
    pub async fn approve(&self, id: &RequestId, via: ApprovalVia) -> Result<Grant, ToolError> {
        let q = self.model.queue();
        let req = q.pending(id)?;
        if !req.udid.same_device(self.model.udid()) {
            return Err(ToolError::OtherPhone);
        }
        let dev = &**self.model.device();
        let grid = Arc::new(dev.read_grid().await.map_err(|e| ToolError::device(&e))?);
        let reply = dev
            .read_icon_state()
            .await
            .map_err(|e| ToolError::device(&e))?;
        // An error reply says nothing about the layout (G4): the request stays pending.
        if tidy_core::error_envelope(&reply).is_some() {
            return Err(ToolError::Device {
                reason: "SpringBoard replied with an error".to_owned(),
            });
        }
        if reply.content_digest() != req.base || *grid != *req.grid {
            q.step(id, QueueEvent::Drifted)?;
            return Err(ToolError::Stale);
        }
        let session = plan::plan(&reply, grid, dev.looks(), &req.ops)?;
        if DraftDigest::of(session.layout()) != req.draft {
            q.step(id, QueueEvent::Drifted)?;
            return Err(ToolError::Stale);
        }
        let approval = Approval::of(self.model.udid(), &session);
        q.step(id, QueueEvent::Approve(via))?;
        Ok(Grant {
            request: id.clone(),
            session: Box::new(session),
            approval,
        })
    }

    /// The human says no to request `id`.
    pub fn deny(&self, id: &RequestId) -> Result<RequestView, ToolError> {
        self.model.queue().step(id, QueueEvent::Deny)
    }

    /// Run the write `grant` approved, to its end, and record its outcome in the request. The
    /// apply's journal is named by the request: a second run of one request never sends.
    pub async fn apply(&self, grant: Grant, host: Host<'_>) -> Result<Report, ApplyError> {
        let Grant {
            request,
            mut session,
            approval,
        } = grant;
        let q = self.model.queue();
        // An approval not used within the queue's time has expired there: nothing is sent.
        match q.status(&request).map(|v| v.state) {
            Some(super::RequestState::Approved { .. }) => {}
            Some(super::RequestState::Expired) => return Err(ApplyError::Expired),
            Some(state) => {
                return Err(ApplyError::Tool(ToolError::NotPending { request, state }));
            }
            None => return Err(ApplyError::Tool(ToolError::NoSuchRequest)),
        }
        let id = ApplyId::parse(&request.0).map_err(|_| ToolError::NoSuchRequest)?;
        let s = &self.settings;
        let dev = &**self.model.device();
        // The same host, borrowed for this call only, so it fits the grant's session.
        let host = Host {
            page_ids: &mut *host.page_ids,
            now: host.now,
            stop_after: host.stop_after,
        };
        let report = crate::run::apply(
            dev,
            &self.stores(),
            ApplyRequest {
                id,
                udid: self.model.udid().clone(),
                session: &mut session,
                approved: approval,
                flags: s.flags,
                policy: s.policy,
                helpers: s.helpers.clone(),
                config: s.config,
                reply_wait: s.reply_wait,
            },
            host,
        )
        .await
        .map_err(ApplyError::Stopped)?;
        let _ = q.step(&request, QueueEvent::Ran(outcome_word(&report.outcome)));
        Ok(report)
    }

    /// Run a Restore the human approved, as its own apply named `id`. See [`crate::restore`].
    pub async fn restore(
        &self,
        offer: RestoreOffer,
        id: ApplyId,
        host: Host<'_>,
    ) -> Result<Report, Stopped> {
        let s = &self.settings;
        crate::run::restore(
            &**self.model.device(),
            &self.stores(),
            RestoreRequest {
                id,
                offer,
                flags: s.flags,
                policy: s.policy,
                helpers: s.helpers.clone(),
                config: s.config,
                reply_wait: s.reply_wait,
            },
            host,
        )
        .await
    }

    /// The human keeps the phone as it is. See [`crate::keep_current`].
    pub fn keep(&self, offer: RestoreOffer) -> Result<(), RecoverError> {
        crate::run::keep_current(&self.stores(), offer)
    }
}
