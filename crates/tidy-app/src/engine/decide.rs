//! A request the model filed, decided at the sheet (O§9).
//!
//! The person's click on the sheet is the only thing here that approves. The engine thread
//! builds [`HumanTools`] for the click, on the phone the editor uses, the same journals and
//! lock, and the queue the chat's [`ModelTools`](tidy_engine::ModelTools) files into. Approving
//! reads the phone again and refuses a phone that holds another state than the request's base
//! (`stale`): the request is never re-based. The write then runs through the same runner as the
//! editor's own Apply, so a backup, the settle window and the readback are the same.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tidy_core::{
    ApplyConfig, ContentDigest, Device, HelperList, Layout, ReadbackPolicy, WireFlags,
};
use tidy_core::{Rebased, Session};
use tidy_engine::tools::{ApprovalVia, RequestId};
use tidy_engine::{
    ApplyError, ApplyId, ApprovalQueue, Host, MemStore, Report, ToolError, WriteDevice,
    WriteSettings,
};

use super::{LoadError, Refreshed, Watched, WatchedBackups, journal_open, page_ids, refresh_one};

/// What a click on Approve hands the engine: the editor's session (the engine reads the phone
/// into it afterwards, keeping its edits, and gives it back) and the request to approve.
pub struct DecideJob {
    pub session: Session,
    pub queue: ApprovalQueue,
    pub request: RequestId,
}

/// A click on Deny.
pub struct DenyJob {
    pub queue: ApprovalQueue,
    pub request: RequestId,
}

/// A write the model asked for and the person approved, ended.
pub struct Ran {
    /// The apply's journal name: the request's id.
    pub id: ApplyId,
    pub report: Report,
    /// tidy's own lines for what the write changes, from the plan the approval made on the fresh
    /// read ([`tidy_engine::Grant::changes`]).
    pub changes: Vec<String>,
    /// The layout the write was planned on, and the content of the read it came from: a Restore
    /// offer of this write lists its moves back to it.
    pub planned_on: (ContentDigest, Layout),
    /// When the backup of the report was saved.
    pub backup_at: Option<SystemTime>,
    /// The write's journal has no end, or could not be read: only Check Phone closes it.
    pub journal_open: bool,
}

/// Why nothing was sent. Fixed words only, in the sheet.
pub enum Refused {
    /// The queue or the phone refused the approval, or the request was no longer approved.
    Tool(ToolError),
    /// The approval was not used in time.
    Expired,
}

/// The end of a click on Approve.
pub struct Decided {
    pub request: RequestId,
    /// The editor's session, read again after the decision, its edits kept.
    pub session: Session,
    /// How that read went. A failed read after a write leaves what the phone shows unknown.
    pub loaded: Result<Rebased, LoadError>,
    pub result: Result<Ran, Refused>,
}

/// The settings of every write of the app: the Demo's pace, the default flags.
fn settings(config: &ApplyConfig) -> WriteSettings {
    WriteSettings {
        flags: WireFlags::default(),
        policy: ReadbackPolicy::default(),
        helpers: HelperList::default(),
        config: *config,
        reply_wait: Duration::from_secs(3),
    }
}

fn tools<'a, D: WriteDevice + 'static>(
    dev: &Arc<Watched<D>>,
    backups: &'a WatchedBackups,
    store: &MemStore,
    queue: ApprovalQueue,
    config: &ApplyConfig,
) -> tidy_engine::HumanTools<Watched<D>, &'a WatchedBackups, MemStore> {
    tidy_engine::HumanTools::new(
        Arc::clone(dev),
        backups,
        Arc::new(store.clone()),
        queue,
        settings(config),
    )
}

pub(super) async fn decide_one<D: WriteDevice + 'static>(
    dev: &Arc<Watched<D>>,
    backups: &WatchedBackups,
    store: &MemStore,
    config: &ApplyConfig,
    job: DecideJob,
) -> Decided {
    let DecideJob {
        session,
        queue,
        request,
    } = job;
    let human = tools(dev, backups, store, queue, config);
    let result = match human.approve(&request, ApprovalVia::AppSheet).await {
        Err(e) => Err(Refused::Tool(e)),
        Ok(grant) => {
            let changes = grant.changes().to_vec();
            let planned = grant.session();
            let planned_on = (planned.observed().content, planned.base().clone());
            let mut ids = page_ids();
            let now = SystemTime::now;
            let ran = human
                .apply(
                    grant,
                    Host {
                        page_ids: &mut ids,
                        now: &now,
                        stop_after: None,
                    },
                )
                .await;
            match ran {
                Ok(report) => Ok(report),
                // The write ran and its request did not record it: the report is what the phone
                // went through.
                Err(ApplyError::Unrecorded { report, .. }) => Ok(*report),
                Err(ApplyError::Expired) => Err(Refused::Expired),
                Err(ApplyError::Tool(e)) => Err(Refused::Tool(e)),
                Err(ApplyError::Stopped(_)) => unreachable!("no stop was asked"),
            }
            .map(|report| {
                let id = ApplyId::parse(&request.0).expect("a request id is a valid apply id");
                let udid = dev.info().udid.clone();
                Ran {
                    backup_at: backups.saved_at(report.backup.as_ref()),
                    journal_open: journal_open(store, &udid, &id),
                    id,
                    report,
                    changes,
                    planned_on,
                }
            })
        }
    };
    // Whatever the click did, the editor reads the phone again: after a write, to show what the
    // phone holds; after a refusal, because the phone is not what the request was planned on.
    let Refreshed { session, loaded } = refresh_one(dev, session).await;
    Decided {
        request,
        session,
        loaded,
        result,
    }
}

pub(super) fn deny_one<D: WriteDevice + 'static>(
    dev: &Arc<Watched<D>>,
    backups: &WatchedBackups,
    store: &MemStore,
    config: &ApplyConfig,
    job: DenyJob,
) -> Result<(), ToolError> {
    let DenyJob { queue, request } = job;
    tools(dev, backups, store, queue, config)
        .deny(&request)
        .map(|_| ())
}
