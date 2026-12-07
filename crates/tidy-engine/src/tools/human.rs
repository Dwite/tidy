//! The human side of the tools (feature `human-gate`): approve or deny a request, run the write,
//! Restore, keep.
//!
//! Approving binds what the request bound. It reads the phone again: another phone, another grid
//! or other content than the request's base is refused and the request goes `stale`, never
//! re-planned on the new state. The ops are planned again on that fresh read, and tidy's change
//! lines of that plan must be the lines the model's proposal showed: the [`Grant`] carries them
//! for the human to see. Only then is an [`Approval`] minted, in this process, for this phone,
//! this draft and this base. The runner checks all three again at its look and right before the
//! send.
//!
//! [`HumanTools::apply`] moves the request to `applying` before the write starts, in one step
//! that refuses an approval whose time ran out or that the human withdrew. From then the write
//! runs to its end, and the request ends `done` with its outcome.

use std::sync::Arc;
use std::time::Duration;

use tidy_core::{ApplyConfig, Backups, HelperList, ReadbackPolicy, Session, WireFlags};

use super::error::ToolError;
use super::queue::QueueEvent;
use super::queue_files::phone_key;
use super::view::{ApprovalVia, RequestId, RequestView};
use super::{ModelTools, plan};
use crate::port::WriteDevice;
use crate::run::{
    ApplyRequest, Approval, Host, RecoverError, Report, RestoreOffer, RestoreRequest, Stopped,
    Stores,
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

/// A request a human approved: the session planned on the fresh read, tidy's lines for what it
/// changes, and the approval of its draft. [`HumanTools::apply`] consumes it. Not `Clone`: one
/// approval, one write.
pub struct Grant {
    request: RequestId,
    session: Box<Session>,
    changes: Vec<String>,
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

    /// tidy's own lines for what the write changes, from the plan this process made on the
    /// fresh read. Names in double quotes are data.
    pub fn changes(&self) -> &[String] {
        &self.changes
    }
}

/// Why [`HumanTools::apply`] gives no report it recorded.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    /// The approval was not used within the queue's time ([`ApprovalQueue::new`](super::ApprovalQueue::new)).
    /// Nothing was sent.
    #[error("the approval expired")]
    Expired,
    /// The request is not approved any more (the human denied it, say). Nothing was sent.
    #[error(transparent)]
    Tool(#[from] ToolError),
    /// The write stopped as a crash would ([`Host::stop_after`]). The request stays `applying`.
    #[error("stopped after {} effects", .0.effects)]
    Stopped(Stopped),
    /// The write ran, but the queue did not take its end. Nothing moves an `applying` request
    /// but its end, and the queue never drops an open one, so this is a bug; the report is the
    /// truth about the phone.
    #[error("the write ran but its request did not record it")]
    Unrecorded {
        report: Box<Report>,
        error: ToolError,
    },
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
        let journals: Arc<dyn crate::JournalReader> = store.clone();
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

    /// Every request, oldest first, or why the queue cannot be read (a directory queue).
    pub fn try_requests(&self) -> Result<Vec<RequestView>, ToolError> {
        self.model.queue().try_list()
    }

    /// The human approves request `id`. Reads the phone; refuses another phone
    /// ([`ToolError::OtherPhone`]) and a phone that holds anything but the request's base
    /// ([`ToolError::Stale`], and the request goes `stale`). Plans the ops again on that read and
    /// refuses a draft that is not the proposal's. The returned [`Grant`] runs the write.
    pub async fn approve(&self, id: &RequestId, via: ApprovalVia) -> Result<Grant, ToolError> {
        let q = self.model.queue();
        let req = q.pending(id)?;
        if req.phone != phone_key(self.model.udid()) {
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
        if reply.content_digest() != req.base || grid.digest() != req.grid {
            q.step(id, QueueEvent::Drifted)?;
            return Err(ToolError::Stale);
        }
        let session = plan::plan(&reply, grid, dev.looks(), &req.ops)?;
        let changes = plan::describe(&session);
        if changes != req.proposal.changes {
            q.step(id, QueueEvent::Drifted)?;
            return Err(ToolError::Stale);
        }
        let approval = Approval::of(self.model.udid(), &session);
        q.step(id, QueueEvent::Approve(via))?;
        Ok(Grant {
            request: id.clone(),
            session: Box::new(session),
            changes,
            approval,
        })
    }

    /// The human says no to request `id`: a pending one, or an approved one whose write has
    /// not started. Its [`Grant`] then sends nothing.
    pub fn deny(&self, id: &RequestId) -> Result<RequestView, ToolError> {
        self.model.queue().step(id, QueueEvent::Deny)
    }

    /// Run the write `grant` approved, to its end, and record its outcome in the request. The
    /// request goes `applying` first, in one step that refuses an expired or withdrawn
    /// approval; from then no clock stops it. The apply's journal is named by the request: a
    /// second run of one request never sends.
    pub async fn apply(&self, grant: Grant, host: Host<'_>) -> Result<Report, ApplyError> {
        let Grant {
            request,
            mut session,
            approval,
            changes: _,
        } = grant;
        let q = self.model.queue();
        let id = ApplyId::parse(&request.0).map_err(|_| ToolError::NoSuchRequest)?;
        match q.step(&request, QueueEvent::Start) {
            Ok(_) => {}
            Err(ToolError::Expired) => return Err(ApplyError::Expired),
            Err(e) => return Err(ApplyError::Tool(e)),
        }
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
        match q.step(&request, QueueEvent::Ran(outcome_word(&report.outcome))) {
            Ok(_) => Ok(report),
            Err(error) => Err(ApplyError::Unrecorded {
                report: Box::new(report),
                error,
            }),
        }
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
