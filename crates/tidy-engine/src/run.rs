//! The runner (O§7): drives [`tidy_core::step`] over a [`WriteDevice`] and the stores.
//!
//! Each effect of the step is done here and answered with one event. The runner owns the I/O and
//! the judging; the step owns every decision. What the runner holds to that:
//!
//! - Every phone reply goes through the editing [`Session`]: the look before the write, every
//!   readback and the precheck are judged by `Session::compare_readback`, which takes only the
//!   phone's last answer. `Session::readback_after_apply` is called only with the `TargetHeld`
//!   of a `Match` that compared against the reply read before the write. When an apply ends
//!   without a match, the last reply goes to `Session::reread_keeping_edits`.
//! - The grid of a write comes from `Device::read_grid`. A metrics failure refuses the write;
//!   there is no default grid here.
//! - The inventory fails closed (G7): a read or decode failure refuses the write.
//! - The backup is saved before the journal intent, and both before the send. A backup is never
//!   overwritten (the store's contract).
//! - The pin book is loaded before anything is planned; a corrupt book refuses the write (G12).
//! - An apply whose journal is not closed blocks new writes on that phone: [`recover`] first.
//!
//! Waits use `tokio::time`, so tests run on tokio's paused clock with no real sleep.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use tidy_core::{
    AbortReason, ApplyConfig, ApplyState, BackupId, Backups, Canon, Conflict, Effect, Ended, Event,
    FailKind, Grid, HelperList, Identity, Inventory, Layout, Lock, Looked, Mark, Observed, Outcome,
    PageUuid, PinBook, PinChange, PinMark, Plan, Precheck, RawReply, ReadbackPolicy, Record,
    Recovery, Seen, Sent, Session, Source, Storage, Udid, Verdict, Warning, WireFlags, WirePayload,
    WriteContext, WriteFacts, build_payload, canon, decode_inventory, fingerprint, pending,
    reconcile, step, validate,
};

use crate::port::{SendError, WriteDevice};
use crate::store::{ApplyId, Journals, Locks, PinLedger, StoreError, WriteLock};

/// The stores one apply uses.
pub struct Stores<'a, B> {
    pub backups: &'a B,
    pub locks: &'a dyn Locks,
    pub journals: &'a dyn Journals,
    pub pins: &'a dyn PinLedger,
}

/// One approved write.
pub struct ApplyRequest<'a> {
    pub id: ApplyId,
    /// The phone the plan was made for. Never optional (P28).
    pub udid: Udid,
    /// The editing session of the phone. Its draft is the target.
    pub session: &'a mut Session,
    /// The draft as the human approved it. The write goes out only while the session's draft
    /// still has its canonical form and its pins.
    pub approved: Layout,
    pub flags: WireFlags,
    pub policy: ReadbackPolicy,
    pub helpers: HelperList,
    pub config: ApplyConfig,
    /// How long a send waits for reply bytes (C5).
    pub reply_wait: Duration,
}

/// What the runner needs from its host: page ids (core has no random source) and the time a
/// backup is named by.
pub struct Host<'a> {
    pub page_ids: &'a mut (dyn FnMut() -> PageUuid + Send),
    pub now: &'a (dyn Fn() -> SystemTime + Sync),
    /// Stop right after this many effects, as if the process died there: no further step, no
    /// release but the drop of the lock. For crash drills and tests.
    pub stop_after: Option<usize>,
}

/// How an apply ended, and what the user should see with it.
#[derive(Debug)]
pub struct Report {
    pub outcome: Outcome,
    /// The backup saved before the send, if the apply got that far.
    pub backup: Option<BackupId>,
    /// The validation warnings of the write (gaps may close, hidden pages show, ...).
    pub warnings: Vec<Warning>,
    /// Edits the session could not keep when it took the phone's state at the end.
    pub conflicts: Vec<Conflict>,
    /// Pages of a verified target, by position among non-empty pages, that went out without
    /// pins and equal a page the phone held: a phone that keeps gaps may keep that page's old
    /// cells, so the app must not claim exact cells for them (documented limit).
    pub cells_not_claimed: Vec<usize>,
    /// Effects performed.
    pub effects: usize,
}

/// The apply stopped as a crash would (see [`Host::stop_after`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stopped {
    pub effects: usize,
}

/// Run one approved write to its end. See the module docs.
pub async fn apply<'r, D: WriteDevice, B: Backups>(
    dev: &D,
    stores: &Stores<'_, B>,
    req: ApplyRequest<'r>,
    host: Host<'r>,
) -> Result<Report, Stopped> {
    let cfg = req.config;
    let stop_after = host.stop_after;
    let mut run = Run {
        dev,
        stores,
        req,
        host,
        lock: None,
        grid: None,
        before: None,
        before_canon: None,
        inventory: None,
        target: None,
        payload: None,
        facts: WriteFacts::default(),
        backup: None,
        pins_only: false,
        book: None,
        last_read: None,
        newest: None,
        matched: false,
        rollback: None,
        rb_before: None,
        rb_inventory: None,
        rolling: false,
        warnings: Vec::new(),
    };
    let mut state = ApplyState::Approved;
    let mut event = Event::Start;
    let mut effects = 0;
    let outcome = loop {
        let (next, effect) = step(state, event, &cfg);
        state = next;
        if let Effect::Done(o) = effect {
            break o;
        }
        event = run.perform(effect).await;
        effects += 1;
        if stop_after == Some(effects) {
            return Err(Stopped { effects });
        }
    };
    Ok(run.finish(outcome, effects))
}

struct Rollback {
    session: Session,
    payload: WirePayload,
    facts: WriteFacts,
}

struct Run<'a, 'r, D, B> {
    dev: &'a D,
    stores: &'a Stores<'a, B>,
    req: ApplyRequest<'r>,
    host: Host<'r>,
    lock: Option<WriteLock>,
    grid: Option<Arc<Grid>>,
    /// The reply the look read: the state before the write.
    before: Option<RawReply>,
    before_canon: Option<Canon>,
    inventory: Option<Inventory>,
    /// The draft as the look validated it.
    target: Option<Layout>,
    payload: Option<WirePayload>,
    facts: WriteFacts,
    backup: Option<BackupId>,
    pins_only: bool,
    book: Option<PinBook>,
    /// The reply of the last readback of the write.
    last_read: Option<RawReply>,
    /// The newest reply of any read.
    newest: Option<RawReply>,
    /// A readback matched and the session took it.
    matched: bool,
    rollback: Option<Rollback>,
    /// The precheck's reply: the state before the rollback.
    rb_before: Option<RawReply>,
    rb_inventory: Option<Inventory>,
    rolling: bool,
    warnings: Vec<Warning>,
}

/// Every judgement of a reply, as the step sees it.
fn seen(v: &Verdict) -> Seen {
    match v {
        Verdict::Match {
            tolerated,
            unverified,
            ..
        } => Seen::Match {
            tolerated: tolerated.clone(),
            unverified: unverified.clone(),
        },
        Verdict::Unchanged => Seen::Unchanged,
        Verdict::Inconclusive { reason, .. } => Seen::Inconclusive(*reason),
        Verdict::Mismatch(m) => Seen::Mismatch {
            known: !m.is_empty() && m.iter().all(|x| x.hint.is_some()),
        },
    }
}

/// What the readback needs to know about a payload (C7, P1-P4).
fn facts_of(p: &WirePayload, inv: &Inventory) -> WriteFacts {
    WriteFacts::new(
        p.ignored()
            .iter()
            .filter_map(|d| tidy_core::BundleId::parse(d.as_str()).ok()),
        inv.iter().map(|a| a.bundle.clone()),
    )
}

/// The canonical form and the pins of every non-empty page: what an approval binds.
fn intent(l: &Layout) -> (Canon, Vec<Vec<(tidy_core::ItemId, tidy_core::Cell)>>) {
    let pins = l
        .pages()
        .iter()
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut v: Vec<_> = p.pins().iter().cloned().collect();
            v.sort();
            v
        })
        .collect();
    (canon(l), pins)
}

fn storage<E>(what: &'static str) -> impl FnOnce(E) -> Storage {
    move |_| Storage(what)
}

impl<D: WriteDevice, B: Backups> Run<'_, '_, D, B> {
    fn udid(&self) -> &Udid {
        &self.req.udid
    }

    fn identity(&self, got: Result<Udid, tidy_core::DeviceError>) -> Identity {
        match got {
            Ok(u)
                if u.same_device(self.udid()) && self.dev.info().udid.same_device(self.udid()) =>
            {
                Identity::Same
            }
            Ok(_) => Identity::Other,
            Err(e) => Identity::Failed(e),
        }
    }

    async fn perform(&mut self, effect: Effect) -> Event {
        match effect {
            Effect::TakeLock => Event::Lock(match self.stores.locks.try_lock(self.udid()) {
                Ok(Some(l)) => {
                    self.lock = Some(l);
                    Lock::Taken
                }
                Ok(None) => Lock::Busy,
                Err(_) => Lock::Failed,
            }),
            Effect::Identify => Event::Identity(self.identity(self.dev.identify().await)),
            Effect::Look => Event::Looked(self.look().await),
            Effect::SaveBackup => Event::BackupSaved(self.save_backup()),
            Effect::Journal(mark) => Event::Journaled(self.journal(mark)),
            Effect::MarkPins(mark) => Event::PinsSaved(self.mark_pins(mark)),
            Effect::Send => {
                let framed = self.payload.as_ref().map(|p| p.framed().clone());
                Event::Sent(self.send(framed).await)
            }
            Effect::SendRollback => {
                self.rolling = true;
                let framed = self.rollback.as_ref().map(|r| r.payload.framed().clone());
                Event::Sent(self.send(framed).await)
            }
            Effect::Reopen { after } => {
                tokio::time::sleep(after).await;
                Event::Reopened(self.identity(self.dev.reopen().await))
            }
            Effect::ReadBack { after } => {
                tokio::time::sleep(after).await;
                Event::ReadBack(self.read_back().await)
            }
            Effect::Precheck => Event::Prechecked(self.precheck().await),
            Effect::PrepareRollback => Event::RollbackReady(self.prepare_rollback()),
            Effect::ReleaseLock => {
                self.lock = None;
                Event::Released
            }
            Effect::Done(_) => unreachable!("the loop ends on Done"),
        }
    }

    /// Read the grid, the inventory and the icon state (last, so it is the last look), then
    /// judge and plan. See [`Looked`].
    async fn look(&mut self) -> Looked {
        let refuse = |r: AbortReason| Looked {
            already: false,
            drift: false,
            plan: Err(r),
        };
        if self.unresolved() {
            return refuse(AbortReason::Unresolved);
        }
        let Ok(book) = self.stores.pins.load(self.udid()) else {
            return refuse(AbortReason::PinLedger);
        };
        let grid = match self.dev.read_grid().await {
            Ok(g) => Arc::new(g),
            Err(e) => return refuse(AbortReason::Device(e)),
        };
        let inventory = match self.dev.read_inventory().await {
            Ok(raw) => match decode_inventory(&raw, &self.req.helpers) {
                Ok(i) => i,
                Err(e) => return refuse(AbortReason::Inventory(e)),
            },
            Err(e) => return refuse(AbortReason::Device(e)),
        };
        let reply = match self.dev.read_icon_state().await {
            Ok(r) => r,
            Err(e) => return refuse(AbortReason::Device(e)),
        };
        self.newest = Some(reply.clone());
        let session = &mut *self.req.session;
        // The draft must still be the approved one, on the phone's grid now.
        if *grid != **session.layout().grid()
            || intent(session.layout()) != intent(&self.req.approved)
        {
            return refuse(AbortReason::PlanChanged);
        }
        // Already applied: the read equals the target exactly (judged against itself as the
        // state before, so no tolerance can count, G9) and the pins are on the phone (G13).
        let verdict = session.compare_readback(
            &reply,
            grid.clone(),
            &reply,
            &WriteFacts::default(),
            &self.req.policy,
        );
        if let Ok(Verdict::Match { held, .. }) = &verdict
            && book.settled(session.layout())
        {
            self.matched = session
                .readback_after_apply(&reply, grid.clone(), held)
                .is_ok();
            return Looked {
                already: true,
                drift: false,
                plan: Err(AbortReason::PlanChanged),
            };
        }
        let old = fingerprint(&canon(session.base()));
        let conflicts = match session.reread_keeping_edits(&reply, grid.clone()) {
            Ok((_, c)) => c,
            Err(e) => return refuse(AbortReason::Unreadable(e)),
        };
        let drift = fingerprint(&canon(session.base())) != old;
        let plan =
            if !conflicts.is_empty() || intent(session.layout()) != intent(&self.req.approved) {
                Err(AbortReason::PlanChanged)
            } else {
                self.plan(&grid, &inventory, &book, &reply)
            };
        self.grid = Some(grid);
        self.inventory = Some(inventory);
        self.book = Some(book);
        self.before = Some(reply);
        Looked {
            already: false,
            drift,
            plan,
        }
    }

    fn plan(
        &mut self,
        grid: &Grid,
        inventory: &Inventory,
        book: &PinBook,
        reply: &RawReply,
    ) -> Result<Plan, AbortReason> {
        let session = &*self.req.session;
        let cx = WriteContext {
            source: Source::of(&self.req.udid, session),
            inventory,
            grid,
            flags: &self.req.flags,
        };
        let v = validate(session.layout(), &cx).map_err(AbortReason::Rejected)?;
        let p = build_payload(&v, inventory, self.host.page_ids).map_err(AbortReason::Payload)?;
        let base = canon(session.base());
        let target = session.layout().clone();
        self.pins_only = base == canon(&target);
        let pins = if book.settled(&target) {
            PinChange::None
        } else if self.pins_only {
            PinChange::Only
        } else {
            PinChange::WithLayout
        };
        debug_assert_eq!(session.base_reply().bytes(), reply.bytes());
        self.warnings = v.warnings().to_vec();
        self.facts = facts_of(&p, inventory);
        self.payload = Some(p);
        self.before_canon = Some(base);
        self.target = Some(target);
        Ok(Plan { pins })
    }

    /// An earlier apply of this phone has a journal that is not closed, or cannot be read.
    fn unresolved(&self) -> bool {
        let j = self.stores.journals;
        let Ok(applies) = j.applies(self.udid()) else {
            return true;
        };
        applies.iter().any(|a| match j.records(self.udid(), a) {
            Ok(r) => pending(&r).is_some(),
            Err(_) => true,
        })
    }

    fn save_backup(&mut self) -> Result<(), Storage> {
        let before = self.before.as_ref().ok_or(Storage("backup"))?;
        let id = self
            .stores
            .backups
            .save(&self.req.udid, before, (self.host.now)())
            .map_err(storage("backup"))?;
        self.backup = Some(id);
        Ok(())
    }

    fn journal(&mut self, mark: Mark) -> Result<(), Storage> {
        let record = match mark {
            Mark::Intent => {
                let (Some(backup), Some(p), Some(before), Some(target)) = (
                    self.backup.clone(),
                    self.payload.as_ref(),
                    self.before_canon.as_ref(),
                    self.target.as_ref(),
                ) else {
                    return Err(Storage("journal"));
                };
                Record::Intent {
                    backup,
                    payload: *p.hash(),
                    before: fingerprint(before),
                    target: fingerprint(&canon(target)),
                    pins_only: self.pins_only,
                }
            }
            Mark::RollbackIntent => Record::RollbackIntent {
                payload: *self
                    .rollback
                    .as_ref()
                    .ok_or(Storage("journal"))?
                    .payload
                    .hash(),
            },
            Mark::End(e) => Record::End(e),
        };
        self.stores
            .journals
            .append(&self.req.udid, &self.req.id, &record)
            .map_err(storage::<StoreError>("journal"))
    }

    fn mark_pins(&mut self, mark: PinMark) -> Result<(), Storage> {
        let (Some(book), Some(target)) = (self.book.as_mut(), self.target.as_ref()) else {
            return Err(Storage("pins"));
        };
        match mark {
            PinMark::Pending => book.mark_pending(target),
            PinMark::Known => book.settle(target, true),
            PinMark::Unknown => book.settle(target, false),
        }
        self.stores.pins.save(book).map_err(storage("pins"))
    }

    async fn send(&self, framed: Option<Bytes>) -> Sent {
        let Some(framed) = framed else {
            return Sent::NotSent;
        };
        match self.dev.send_icon_state(&framed, self.req.reply_wait).await {
            Ok(_) => Sent::Flushed,
            Err(SendError::NotSent(_)) => Sent::NotSent,
            Err(SendError::Uncertain(_)) => Sent::Uncertain,
        }
    }

    /// Read and judge: against the draft while the write is checked, against the backup once
    /// the rollback went out.
    async fn read_back(&mut self) -> Seen {
        let Ok(reply) = self.dev.read_icon_state().await else {
            return Seen::Unreadable;
        };
        self.newest = Some(reply.clone());
        let Some(grid) = self.grid.clone() else {
            return Seen::Unreadable;
        };
        if self.rolling {
            let (Some(rb), Some(before)) = (self.rollback.as_mut(), self.rb_before.as_ref()) else {
                return Seen::Unreadable;
            };
            return rb
                .session
                .compare_readback(&reply, grid, before, &rb.facts, &self.req.policy)
                .map_or(Seen::Unreadable, |v| seen(&v));
        }
        self.last_read = Some(reply.clone());
        self.judge(&reply, grid)
    }

    /// Judge a reply against the draft. A `Match` hands its proof straight to
    /// `readback_after_apply`, while the reply is still the phone's last answer.
    fn judge(&mut self, reply: &RawReply, grid: Arc<Grid>) -> Seen {
        let Some(before) = self.before.as_ref() else {
            return Seen::Unreadable;
        };
        let session = &mut *self.req.session;
        match session.compare_readback(reply, grid.clone(), before, &self.facts, &self.req.policy) {
            Ok(v) => {
                if let Some(held) = v.held() {
                    self.matched = session.readback_after_apply(reply, grid, held).is_ok();
                }
                seen(&v)
            }
            Err(_) => Seen::Unreadable,
        }
    }

    /// G10: identity, inventory and the phone again, before any rollback.
    async fn precheck(&mut self) -> Precheck {
        let unreadable = |same_phone| Precheck {
            same_phone,
            inventory_same: false,
            stable: false,
            seen: Seen::Unreadable,
        };
        match self.identity(self.dev.identify().await) {
            Identity::Same => {}
            Identity::Other => return unreadable(false),
            Identity::Failed(_) => return unreadable(true),
        }
        let fresh = match self.dev.read_inventory().await {
            Ok(raw) => decode_inventory(&raw, &self.req.helpers).ok(),
            Err(_) => None,
        };
        let inventory_same = match (&fresh, &self.inventory) {
            (Some(f), Some(used)) => f.stamp() == used.stamp(),
            _ => false,
        };
        self.rb_inventory = fresh;
        let Ok(reply) = self.dev.read_icon_state().await else {
            return unreadable(true);
        };
        self.newest = Some(reply.clone());
        let stable = self
            .last_read
            .as_ref()
            .is_some_and(|l| l.bytes() == reply.bytes());
        self.rb_before = Some(reply.clone());
        let Some(grid) = self.grid.clone() else {
            return unreadable(true);
        };
        Precheck {
            same_phone: true,
            inventory_same,
            stable,
            seen: self.judge(&reply, grid),
        }
    }

    /// The payload of the backup, against the inventory the precheck read.
    fn prepare_rollback(&mut self) -> Result<(), Storage> {
        let fail = Storage("rollback");
        let (Some(grid), Some(inv), Some(id)) = (
            self.grid.clone(),
            self.rb_inventory.as_ref(),
            self.backup.as_ref(),
        ) else {
            return Err(fail);
        };
        let reply = self
            .stores
            .backups
            .load(&self.req.udid, id)
            .map_err(|_| fail)?;
        let (session, _) =
            Session::read(&reply, grid.clone(), self.dev.looks()).map_err(|_| fail)?;
        let cx = WriteContext {
            source: Source::of(&self.req.udid, &session),
            inventory: inv,
            grid: &grid,
            flags: &self.req.flags,
        };
        let v = validate(session.layout(), &cx).map_err(|_| fail)?;
        let payload = build_payload(&v, inv, self.host.page_ids).map_err(|_| fail)?;
        let facts = facts_of(&payload, inv);
        self.rollback = Some(Rollback {
            session,
            payload,
            facts,
        });
        Ok(())
    }

    /// The report. A session that did not take a matched read takes the newest one, keeping
    /// its edits.
    fn finish(self, outcome: Outcome, effects: usize) -> Report {
        let mut conflicts = Vec::new();
        if !self.matched
            && let (Some(reply), Some(grid)) = (&self.newest, &self.grid)
            && let Ok((_, c)) = self.req.session.reread_keeping_edits(reply, grid.clone())
        {
            conflicts = c;
        }
        let cells_not_claimed = match (&outcome, &self.target, &self.before_canon) {
            (Outcome::Verified { .. }, Some(target), Some(before)) => {
                let keys = canon(target);
                target
                    .pages()
                    .iter()
                    .filter(|p| !p.is_empty())
                    .zip(keys.pages())
                    .enumerate()
                    .filter(|(_, (p, k))| p.pins().is_empty() && before.pages().contains(k))
                    .map(|(i, _)| i)
                    .collect()
            }
            _ => Vec::new(),
        };
        Report {
            outcome,
            backup: self.backup,
            warnings: self.warnings,
            conflicts,
            cells_not_claimed,
            effects,
        }
    }
}

/// How one pending apply was closed.
#[derive(Debug, PartialEq, Eq)]
pub struct Recovered {
    pub apply: ApplyId,
    pub outcome: Outcome,
    /// The journal now ends. `false`: it stays open (the phone did not answer, another phone
    /// did, or the journal is corrupt), and writes stay blocked.
    pub closed: bool,
}

/// Why recovery did not run.
#[derive(Debug, thiserror::Error)]
pub enum RecoverError {
    #[error("another apply holds the write lock")]
    LockBusy,
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Close every apply of `udid` that a crash cut short, by reading the phone (O§7). Never a
/// write: a phone in neither state is a [`FailKind::RecoveryRequired`] for a human, and an
/// uncertain rollback is not sent again (G11).
pub async fn recover<D: tidy_core::Device, B: Backups>(
    dev: &D,
    stores: &Stores<'_, B>,
    udid: &Udid,
) -> Result<Vec<Recovered>, RecoverError> {
    let _lock = stores.locks.try_lock(udid)?.ok_or(RecoverError::LockBusy)?;
    let mut out = Vec::new();
    for apply in stores.journals.applies(udid)? {
        let Ok(records) = stores.journals.records(udid, &apply) else {
            out.push(Recovered {
                apply,
                outcome: Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable)),
                closed: false,
            });
            continue;
        };
        let Some(p) = pending(&records) else {
            continue;
        };
        let seen = observe(dev, stores, udid, &p.backup).await;
        let (outcome, close) = reconcile(&p, &seen);
        let closed = close
            && stores
                .journals
                .append(udid, &apply, &Record::End(Ended::of(&outcome)))
                .is_ok();
        out.push(Recovered {
            apply,
            outcome,
            closed,
        });
    }
    Ok(out)
}

async fn observe<D: tidy_core::Device, B: Backups>(
    dev: &D,
    stores: &Stores<'_, B>,
    udid: &Udid,
    backup: &BackupId,
) -> Observed {
    match dev.identify().await {
        Ok(u) if u.same_device(udid) && dev.info().udid.same_device(udid) => {}
        Ok(_) => return Observed::OtherDevice,
        Err(_) => return Observed::Unreadable,
    }
    let Ok(grid) = dev.read_grid().await else {
        return Observed::Unreadable;
    };
    let Ok(reply) = dev.read_icon_state().await else {
        return Observed::Unreadable;
    };
    let Ok((session, _)) = Session::read(&reply, Arc::new(grid), dev.looks()) else {
        return Observed::Unreadable;
    };
    let same = stores
        .backups
        .load(udid, backup)
        .is_ok_and(|b| b.bytes() == reply.bytes());
    Observed::Phone {
        same_bytes_as_backup: same,
        canon: fingerprint(&canon(session.layout())),
    }
}
