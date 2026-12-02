//! The runner (O§7): drives [`tidy_core::step`] over a [`WriteDevice`] and the stores.
//!
//! Each effect of the step is done here and answered with one event. The runner owns the I/O and
//! the judging; the step owns every decision. What the runner holds to that:
//!
//! - No automatic rollback (user decision 2026-12-01). A write that leaves the phone in neither
//!   state ends `RecoveryRequired`; the [`Report`] carries the difference and a
//!   [`RestoreOffer`]. Only [`restore`], called with that offer after a human approved it, sends
//!   the backup, as an apply of its own with a fresh look: it refuses when the phone changed since
//!   the human saw it.
//! - Every phone reply goes through an editing [`Session`]: the look before the write and every
//!   readback are judged by `Session::compare_readback`, which takes only the phone's last
//!   answer. A reply that is not the last answer any more is read again, never planned from.
//!   `Session::readback_after_apply` is called only with the `TargetHeld` of a `Match`, and a
//!   match at the end of a successful window counts only when it succeeds. If the window does
//!   not verify, the newest reply goes to `Session::reread_keeping_edits`, and its conflicts join those of the look.
//! - The grid of a write comes from `Device::read_grid`. A metrics failure refuses the write;
//!   there is no default grid here.
//! - The inventory fails closed (G7): a read or decode failure refuses the write.
//! - The backup is saved before the journal intent, and both before the send. A backup is never
//!   overwritten (the store's contract). The intent is exclusive: a reused apply id never sends.
//! - The pin book is loaded before anything is planned; a corrupt book refuses the write (G12).
//!   Before the send every entry is marked unknown.
//! - An apply whose journal is not closed blocks new writes on that phone: [`recover`] first.
//! - Every device call has a deadline ([`ApplyConfig::deadline`]). A read past it failed; a send
//!   past it is uncertain and never sent again (G11). A stalled call cannot keep the lock.
//! - Right before the send, after the backup, the intent and the pin book are durable, the look
//!   is checked again: the phone gave no answer since the reply the look planned from (its
//!   number in `Looks`), and the approved content is still what goes out. Otherwise nothing is
//!   sent ([`tidy_core::Event::Withheld`]).
//! - Evidence comes only from a reply that is still the phone's last answer when it is used: a
//!   readback, the reply the user's session takes at the end, and every read of recovery.
//! - A [`RestoreOffer`] names its phone and the content of its backup. A Restore runs only on
//!   that phone, sends only that content, and refuses a phone whose read is view-only (G3).
//! - A Restore offer is durable until a human decides it. The journal of an apply that ended
//!   `Changed` holds it ([`tidy_core::open_offer`]), and [`recover`] offers it again each time.
//!   A Restore that lands, or finds the phone already restored, records the decision; so does
//!   [`keep_current`]. Nothing else closes an offer.
//! - An [`Approval`] binds the content of the phone state the human planned on. A look that
//!   finds other content is drift, also after the session took the new read: only a fresh
//!   approval sends.
//!
//! Waits use `tokio::time`, so tests run on tokio's paused clock with no real sleep.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tidy_core::{
    AbortReason, ApplyConfig, ApplyState, BackupId, Backups, Canon, ConfigError, Conflict,
    ContentDigest, Decision, DecodeError, Device, DeviceError, Effect, Ended, Event, FailKind,
    Grid, HelperList, Identity, Inventory, ItemId, Layout, Lock, Looked, Looks, Mark, Mismatch,
    Observed, Op, OpenOffer, Outcome, PageUuid, PhoneRead, PinBook, PinChange, PinMark, PinStatus,
    Plan, RawReply, Readback, ReadbackPolicy, Record, Recovery, Seen, Sent, Session, SettlePolicy,
    SettleWindow, Source, Storage, Udid, Unverifiable, Verdict, Warning, WireFlags, WirePayload,
    Write, WriteContext, WriteFacts, WriteKind, build_payload, canon, decode_inventory,
    error_envelope, judge, open_offer, pending, reconcile, step, validate,
};

use crate::port::{SendError, WriteDevice};
use crate::store::{ApplyId, Journals, Locks, PinLedger, StoreError, WriteLock};

/// How often the look reads the phone again when its reply was not the phone's last answer.
const LOOK_TRIES: usize = 3;

/// The stores used by apply, recovery, and Restore.
pub struct Stores<'a, B> {
    backups: &'a B,
    locks: &'a dyn Locks,
    journals: &'a dyn Journals,
    pins: &'a dyn PinLedger,
}

impl<'a, B> Stores<'a, B> {
    /// Bind the lock, journals, and pin book to one store. For disk storage, open the
    /// [`FileStore`](crate::FileStore) once and handle its error before constructing this value.
    pub fn new(backups: &'a B, store: &'a (impl Locks + Journals + PinLedger)) -> Self {
        Self {
            backups,
            locks: store,
            journals: store,
            pins: store,
        }
    }
}

/// One approved write.
pub struct ApplyRequest<'a> {
    /// The approval's journal name. Reuse it for retries of that approval. A journal of this
    /// id refuses another send.
    pub id: ApplyId,
    /// The phone the plan was made for. Never optional (P28).
    pub udid: Udid,
    /// The editing session of the phone. Its draft is the target.
    pub session: &'a mut Session,
    /// What the human approved. The write goes out only while the session's draft still has the
    /// approved draft's canonical form and pins, and the phone still holds the content the
    /// approval was planned on.
    pub approved: Approval,
    pub flags: WireFlags,
    pub policy: ReadbackPolicy,
    pub helpers: HelperList,
    pub config: ApplyConfig,
    /// How long a send waits for reply bytes (C5).
    pub reply_wait: Duration,
}

/// A Restore a human approved, after a [`FailKind::RecoveryRequired`].
pub struct RestoreRequest {
    /// The restore's own journal name. Used once.
    pub id: ApplyId,
    /// From the [`Report`] or the [`Recovered`] the human saw. It names the phone: a Restore
    /// runs only on the phone the offer was made for.
    pub offer: RestoreOffer,
    pub flags: WireFlags,
    pub policy: ReadbackPolicy,
    pub helpers: HelperList,
    /// `force` does not apply: a Restore never writes over a phone that changed since the human
    /// saw it.
    pub config: ApplyConfig,
    pub reply_wait: Duration,
}

/// What a human approved for a write: the draft as they saw it, and the content of the phone
/// state it was planned on (the session's base). Make it when the human approves, never later.
///
/// The write refuses a phone that holds other content ([`AbortReason::Drift`], unless
/// `force`), also on a retry after a drift refreshed the session: a refresh never makes an old
/// approval valid again. `Debug` shows the base digest and the page count only.
#[derive(Clone, PartialEq)]
pub struct Approval {
    layout: Layout,
    base: ContentDigest,
}

impl Approval {
    /// The approval of `session`'s draft, on the session's base.
    pub fn of(session: &Session) -> Self {
        Self {
            layout: session.layout().clone(),
            base: session.base_reply().content_digest(),
        }
    }

    /// The approved draft.
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// The content of the phone state the draft was planned on.
    pub fn base(&self) -> ContentDigest {
        self.base
    }
}

impl fmt::Debug for Approval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Approval")
            .field("base", &self.base)
            .field("pages", &self.layout.pages().len())
            .finish()
    }
}

/// What a human approves when they approve a Restore: the phone, the backup to send and its
/// content, the phone state they were shown, and the pins of the backup's pages that tidy knew
/// before the failed write. A Restore or [`keep_current`] consumes it. The offer stays open in
/// the journal of the apply that failed ([`RestoreOffer::source`]) until a Restore of it lands or
/// the human keeps the phone as it is, so [`recover`] offers it again.
///
/// ```compile_fail,E0599
/// use tidy_engine::RestoreOffer;
///
/// fn duplicate(offer: RestoreOffer) -> (RestoreOffer, RestoreOffer) {
///     (offer.clone(), offer)
/// }
/// ```
#[derive(PartialEq, Eq)]
pub struct RestoreOffer {
    udid: Udid,
    source: ApplyId,
    backup: BackupId,
    backup_content: ContentDigest,
    seen: ContentDigest,
    pins: Option<PinBook>,
}

impl RestoreOffer {
    /// The phone the offer was made for. A Restore identifies it and refuses any other.
    pub fn udid(&self) -> &Udid {
        &self.udid
    }

    /// The content of the backup the human approved. A Restore refuses a backup that loads with
    /// other content.
    pub fn backup_content(&self) -> ContentDigest {
        self.backup_content
    }

    /// The apply whose journal holds the offer: the apply that ended `Changed`.
    pub fn source(&self) -> &ApplyId {
        &self.source
    }

    /// The backup a Restore sends.
    pub fn backup(&self) -> &BackupId {
        &self.backup
    }

    /// The content of the phone state shown with the offer. A Restore refuses a phone that
    /// holds anything else.
    pub fn seen(&self) -> ContentDigest {
        self.seen
    }

    /// Whether the pins of the backup's pages are known (the offer of a live apply), so a
    /// Restore can send them again. An offer from recovery has none: every restored page's
    /// cells stay unclaimed.
    pub fn pins_known(&self) -> bool {
        self.pins.is_some()
    }
}

impl fmt::Debug for RestoreOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RestoreOffer")
            .field("udid", &self.udid)
            .field("source", &self.source)
            .field("backup", &self.backup)
            .field("backup_content", &self.backup_content)
            .field("seen", &self.seen)
            .field("pins_known", &self.pins.is_some())
            .finish()
    }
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
///
/// `Debug` shows counts for the conflicts and the difference: they hold folder names and ids.
/// The editor reads them through [`Report::conflicts`] and [`Report::difference`].
pub struct Report {
    pub outcome: Outcome,
    /// A store failure the caller can diagnose alongside the outcome.
    pub store_error: Option<StoreError>,
    /// The backup saved before the send, if the apply got that far.
    pub backup: Option<BackupId>,
    /// The validation warnings of the write (gaps may close, hidden pages show, ...).
    pub warnings: Vec<Warning>,
    /// Pages of a verified target, by position among non-empty pages, whose exact cells the app
    /// must not claim: pages that went out without pins and equal a page the phone held (a phone
    /// that keeps gaps may keep that page's old cells), after a Restore every page that went out
    /// without pins (the backup's gaps are not known), and, when the pins are
    /// [`PinStatus::Unknown`](tidy_core::PinStatus::Unknown), every page that went out with pins
    /// (G13: they may not have landed).
    pub cells_not_claimed: Vec<usize>,
    /// Effects performed.
    pub effects: usize,
    conflicts: Vec<Conflict>,
    difference: Vec<Mismatch>,
    restore: Option<RestoreOffer>,
}

impl Report {
    /// Edits the session could not keep when it took the phone's state: at the look before the
    /// write, and at the end.
    pub fn conflicts(&self) -> &[Conflict] {
        &self.conflicts
    }

    /// How the newest fresh readback differs from the target when the write ends in
    /// [`Recovery::Changed`] and that readback is a mismatch. Empty otherwise.
    pub fn difference(&self) -> &[Mismatch] {
        &self.difference
    }

    /// The Restore a human may approve after [`Recovery::Changed`]. The apply's journal keeps it
    /// open: if this report is lost, [`recover`] offers it again.
    pub fn restore_offer(&self) -> Option<&RestoreOffer> {
        self.restore.as_ref()
    }

    /// Take the offer to pass to [`restore`] after the human approves it.
    pub fn take_restore_offer(&mut self) -> Option<RestoreOffer> {
        self.restore.take()
    }
}

impl fmt::Debug for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Report")
            .field("outcome", &self.outcome)
            .field("store_error", &self.store_error)
            .field("backup", &self.backup)
            .field("warnings", &self.warnings)
            .field("cells_not_claimed", &self.cells_not_claimed)
            .field("effects", &self.effects)
            .field("conflicts", &self.conflicts.len())
            .field("difference", &self.difference.len())
            .field("restore", &self.restore)
            .finish()
    }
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
    let p = Params {
        id: req.id,
        udid: req.udid,
        flags: req.flags,
        policy: req.policy,
        helpers: req.helpers,
        cfg: req.config,
        reply_wait: req.reply_wait,
    };
    let job = Job::Apply {
        session: req.session,
        approved: req.approved,
    };
    drive(dev, stores, p, job, host).await
}

/// Run a Restore a human approved: send the offer's backup, once, as an apply of its own, on the
/// offer's phone. It refuses an offer that is not open any more ([`AbortReason::OfferClosed`]).
/// When it lands (`Restored`), or finds the phone already restored (`AlreadyApplied`), it
/// records the decision in the offer's journal, under the lock. Its look re-identifies the phone ([`AbortReason::OtherDevice`] for any other),
/// reads the inventory and the phone again, and refuses when the phone holds anything but the
/// state the offer showed ([`AbortReason::Drift`]), when the backup loads with other content
/// than the offer's ([`AbortReason::PlanChanged`]), or when the phone's read is view-only
/// ([`AbortReason::ViewOnly`], G3). The pin book is marked unknown before the send; the backup's
/// pages get the pins the offer knew.
pub async fn restore<D: WriteDevice, B: Backups>(
    dev: &D,
    stores: &Stores<'_, B>,
    req: RestoreRequest,
    host: Host<'_>,
) -> Result<Report, Stopped> {
    let p = Params {
        id: req.id,
        udid: req.offer.udid.clone(),
        flags: req.flags,
        policy: req.policy,
        helpers: req.helpers,
        cfg: ApplyConfig {
            force: false,
            ..req.config
        },
        reply_wait: req.reply_wait,
    };
    let job = Job::Restore {
        offer: req.offer,
        session: None,
    };
    drive(dev, stores, p, job, host).await
}

async fn drive<'r, D: WriteDevice, B: Backups>(
    dev: &D,
    stores: &Stores<'_, B>,
    p: Params,
    job: Job<'r>,
    host: Host<'r>,
) -> Result<Report, Stopped> {
    let cfg = p.cfg;
    let stop_after = host.stop_after;
    let reply_wait_ok = p.reply_wait <= ApplyConfig::MAX_REPLY_WAIT;
    let mut run = Run {
        dev,
        stores,
        p,
        job,
        host,
        lock: None,
        grid: None,
        before: None,
        before_look: None,
        before_canon: None,
        inventory: None,
        target: None,
        target_content: None,
        limits: Vec::new(),
        payload: None,
        facts: WriteFacts::default(),
        backup: None,
        pins_only: false,
        book: None,
        book_before: None,
        newest: None,
        matched: false,
        conflicts: Vec::new(),
        difference: Vec::new(),
        warnings: Vec::new(),
        store_error: None,
    };
    if !reply_wait_ok {
        let o = Outcome::Aborted(AbortReason::Config(ConfigError::ReplyWaitTooLong));
        return Ok(run.finish(o, 0));
    }
    let mut state = ApplyState::Approved;
    let mut event = Event::Start;
    let mut effects = 0;
    let outcome = loop {
        let (next, effect) = step(state, event, &cfg);
        state = next;
        if let Effect::Done(o) = effect {
            break o;
        }
        event = run.perform(effect, &state).await;
        effects += 1;
        if stop_after == Some(effects) {
            return Err(Stopped { effects });
        }
    };
    Ok(run.finish(outcome, effects))
}

struct Params {
    id: ApplyId,
    udid: Udid,
    flags: WireFlags,
    policy: ReadbackPolicy,
    helpers: HelperList,
    cfg: ApplyConfig,
    reply_wait: Duration,
}

/// What is written: the approved draft of the user's session, or a backup.
enum Job<'r> {
    Apply {
        session: &'r mut Session,
        approved: Approval,
    },
    Restore {
        offer: RestoreOffer,
        /// The backup as a session, its draft with the offer's known pins. Made by the look.
        session: Option<Box<Session>>,
    },
}

impl Job<'_> {
    fn kind(&self) -> WriteKind {
        match self {
            Self::Apply { .. } => WriteKind::Apply,
            Self::Restore { .. } => WriteKind::Restore,
        }
    }

    /// The session that judges readbacks against the target.
    fn session(&mut self) -> Option<&mut Session> {
        match self {
            Self::Apply { session, .. } => Some(session),
            Self::Restore { session, .. } => session.as_deref_mut(),
        }
    }
}

struct Run<'a, 'r, D, B> {
    dev: &'a D,
    stores: &'a Stores<'a, B>,
    p: Params,
    job: Job<'r>,
    host: Host<'r>,
    lock: Option<WriteLock>,
    grid: Option<Arc<Grid>>,
    /// The reply the look read: the state before the write.
    before: Option<RawReply>,
    /// The number of that reply's look in the phone's `Looks`. The send goes out only while it
    /// is still the last look.
    before_look: Option<u64>,
    before_canon: Option<Canon>,
    inventory: Option<Inventory>,
    /// The draft as the look validated it.
    target: Option<Layout>,
    /// The content the write must leave: an exact match.
    target_content: Option<ContentDigest>,
    limits: Vec<Unverifiable>,
    payload: Option<WirePayload>,
    facts: WriteFacts,
    backup: Option<BackupId>,
    pins_only: bool,
    book: Option<PinBook>,
    /// The pin book as the look loaded it, before this write marked it: the pins a Restore of
    /// the backup can send again.
    book_before: Option<PinBook>,
    /// The newest reply that was the phone's last answer when it was judged.
    newest: Option<(RawReply, Arc<Grid>)>,
    /// A readback matched and the session took it.
    matched: bool,
    conflicts: Vec<Conflict>,
    /// The mismatches of the newest fresh readback, if it was a mismatch.
    difference: Vec<Mismatch>,
    warnings: Vec<Warning>,
    store_error: Option<StoreError>,
}

/// Every judgment of a reply, as the step sees it.
fn seen(v: &Verdict) -> Seen {
    match v {
        Verdict::Match { tolerated, .. } => Seen::Match {
            tolerated: tolerated.clone(),
        },
        Verdict::Unchanged => Seen::Unchanged,
        Verdict::Inconclusive { reason, .. } => Seen::Inconclusive(*reason),
        Verdict::Mismatch(_) => Seen::Mismatch,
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
fn intent(l: &Layout) -> (Canon, Vec<Vec<(ItemId, tidy_core::Cell)>>) {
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

/// `call`, within `deadline`. Past it the call failed with a timeout, and the phone's record of
/// answers is told: the request may have reached the phone, so no earlier proof holds.
async fn bounded<T>(
    looks: &Looks,
    deadline: Duration,
    op: Op,
    call: impl Future<Output = Result<T, DeviceError>>,
) -> Result<T, DeviceError> {
    if let Ok(r) = tokio::time::timeout(deadline, call).await {
        r
    } else {
        looks.saw_other();
        Err(DeviceError::Timeout(op))
    }
}

/// Why a look stopped before it had a plan.
fn refuse(r: AbortReason) -> Looked {
    Looked {
        already: false,
        drift: false,
        plan: Err(r),
    }
}

impl<D: WriteDevice, B: Backups> Run<'_, '_, D, B> {
    fn udid(&self) -> &Udid {
        &self.p.udid
    }

    fn identity(&self, got: Result<Udid, DeviceError>) -> Identity {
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

    async fn call<T>(
        &self,
        op: Op,
        call: impl Future<Output = Result<T, DeviceError>>,
    ) -> Result<T, DeviceError> {
        bounded(self.dev.looks(), self.p.cfg.deadline, op, call).await
    }

    fn store_failure<T>(&mut self, error: StoreError, fallback: T) -> T {
        self.store_error = Some(error);
        fallback
    }

    async fn perform(&mut self, effect: Effect, state: &ApplyState) -> Event {
        match effect {
            Effect::TakeLock => Event::Lock(match self.stores.locks.try_lock(self.udid()) {
                Ok(Some(l)) => {
                    self.lock = Some(l);
                    Lock::Taken
                }
                Ok(None) => Lock::Busy,
                Err(error) => self.store_failure(error, Lock::Failed),
            }),
            Effect::Identify => {
                let got = self.call(Op::Identify, self.dev.identify()).await;
                Event::Identity(self.identity(got))
            }
            Effect::Look => Event::Looked(self.look().await),
            Effect::SaveBackup => Event::BackupSaved(self.save_backup()),
            Effect::Journal(mark) => Event::Journaled(self.journal(mark)),
            Effect::MarkPins(mark) => Event::PinsSaved(self.mark_pins(mark)),
            Effect::Send => match self.recheck() {
                Some(r) => Event::Withheld(r),
                None => Event::Sent(self.send().await),
            },
            Effect::Reopen { after } => {
                tokio::time::sleep(after).await;
                let got = self.call(Op::Identify, self.dev.reopen()).await;
                Event::Reopened(self.identity(got))
            }
            Effect::ReadBack { after } => {
                tokio::time::sleep(after).await;
                let ApplyState::ReadingBack { w, seen } = state else {
                    unreachable!("only the readback state asks for a readback");
                };
                Event::ReadBack(self.read_back(w, seen).await)
            }
            Effect::ReleaseLock => {
                if let ApplyState::Releasing(o) = state {
                    self.decide(o);
                }
                self.lock = None;
                Event::Released
            }
            Effect::Done(_) => unreachable!("the loop ends on Done"),
        }
    }

    /// Read the grid, the inventory and the icon state (last, so it is the last look), then
    /// judge and plan. See [`Looked`].
    async fn look(&mut self) -> Looked {
        if let Err(reason) = self.check_journals() {
            return refuse(reason);
        }
        let book = match self.stores.pins.load(self.udid()) {
            Ok(book) => book,
            Err(error) => return refuse(self.store_failure(error, AbortReason::PinLedger)),
        };
        let grid = match self.call(Op::Metrics, self.dev.read_grid()).await {
            Ok(g) => Arc::new(g),
            Err(e) => return refuse(AbortReason::Device(e)),
        };
        let inventory = match self.call(Op::Inventory, self.dev.read_inventory()).await {
            Ok(raw) => match decode_inventory(&raw, &self.p.helpers) {
                Ok(i) => i,
                Err(e) => return refuse(AbortReason::Inventory(e)),
            },
            Err(e) => return refuse(AbortReason::Device(e)),
        };
        if let Job::Restore { offer, session } = &mut self.job {
            match self.stores.backups.load(&self.p.udid, &offer.backup) {
                Ok(reply) if reply.content_digest() != offer.backup_content => {
                    return refuse(AbortReason::PlanChanged);
                }
                Ok(reply) => match Session::read(&reply, grid.clone(), self.dev.looks()) {
                    Ok((mut s, _)) => {
                        give_pins(&mut s, offer.pins.as_ref());
                        *session = Some(Box::new(s));
                    }
                    Err(e) => return refuse(AbortReason::Unreadable(e)),
                },
                Err(_) => return refuse(AbortReason::Storage(Storage("backup"))),
            }
        }
        // The draft must still be the approved one, on the phone's grid now.
        if let Job::Apply { session, approved } = &self.job
            && (*grid != **session.layout().grid()
                || intent(session.layout()) != intent(approved.layout()))
        {
            return refuse(AbortReason::PlanChanged);
        }
        let reply = match self.last_look(&grid, &book).await {
            Ok(Some(reply)) => reply,
            Ok(None) => {
                return Looked {
                    already: true,
                    drift: false,
                    plan: Err(AbortReason::PlanChanged),
                };
            }
            Err(r) => return refuse(r),
        };
        let (drift, plan) = match self.job.kind() {
            WriteKind::Apply => self.look_apply(&reply, &grid),
            WriteKind::Restore => self.look_restore(&reply, &grid),
        };
        let plan = plan.and_then(|()| self.plan(&grid, &inventory, &book, &reply));
        self.grid = Some(grid);
        self.inventory = Some(inventory);
        self.book_before = Some(book.clone());
        self.book = Some(book);
        self.before_look = self.dev.looks().look_of(&reply);
        self.before = Some(reply);
        Looked {
            already: false,
            drift,
            plan,
        }
    }

    /// Read the icon state until the session judges a reply that is still the phone's last
    /// answer, at most [`LOOK_TRIES`] times. A reply another answer superseded is never planned
    /// from (review round 1, PR 15). `Ok(None)`: the phone already holds the target, pins
    /// included (G13), and the session took the read.
    async fn last_look(
        &mut self,
        grid: &Arc<Grid>,
        book: &PinBook,
    ) -> Result<Option<RawReply>, AbortReason> {
        let mut why = DecodeError::NotTheLastLook;
        for _ in 0..LOOK_TRIES {
            let reply = self
                .call(Op::IconState, self.dev.read_icon_state())
                .await
                .map_err(AbortReason::Device)?;
            let policy = self.p.policy;
            let Some(session) = self.job.session() else {
                return Err(AbortReason::Storage(Storage("backup")));
            };
            // Judged against itself as the state before: no tolerance can count (G9), so a
            // `Match` is the exact target.
            let verdict = match session.compare_readback(
                &reply,
                grid.clone(),
                &reply,
                &WriteFacts::default(),
                &policy,
            ) {
                Ok(v) => v,
                Err(DecodeError::NotTheLastLook) => continue,
                Err(e) => return Err(AbortReason::Unreadable(e)),
            };
            let Some(held) = verdict.held().filter(|_| book.settled(session.layout())) else {
                return Ok(Some(reply));
            };
            match session.readback_after_apply(&reply, grid.clone(), held) {
                Ok(_) => {
                    self.matched = true;
                    return Ok(None);
                }
                // Another answer came between the match and its use: read again.
                Err(e) => why = e,
            }
        }
        Err(AbortReason::Unreadable(why))
    }

    /// The user's session takes the read and keeps its edits. Drift means the phone holds other
    /// content than the approval's base, whatever base the session has now. Conflicts or a
    /// changed draft invalidate the plan.
    fn look_apply(
        &mut self,
        reply: &RawReply,
        grid: &Arc<Grid>,
    ) -> (bool, Result<(), AbortReason>) {
        let Job::Apply { session, approved } = &mut self.job else {
            return (false, Err(AbortReason::PlanChanged));
        };
        let conflicts = match session.reread_keeping_edits(reply, grid.clone()) {
            Ok((_, c)) => c,
            Err(e) => return (false, Err(AbortReason::Unreadable(e))),
        };
        let drift = reply.content_digest() != approved.base;
        let changed =
            !conflicts.is_empty() || intent(session.layout()) != intent(approved.layout());
        self.before_canon = Some(canon(session.base()));
        self.conflicts.extend(conflicts);
        (
            drift,
            if changed {
                Err(AbortReason::PlanChanged)
            } else {
                Ok(())
            },
        )
    }

    /// A Restore writes only over the state the human saw.
    fn look_restore(
        &mut self,
        reply: &RawReply,
        grid: &Arc<Grid>,
    ) -> (bool, Result<(), AbortReason>) {
        let Job::Restore { offer, .. } = &self.job else {
            return (false, Err(AbortReason::PlanChanged));
        };
        let drift = reply.content_digest() != offer.seen;
        match Session::read(reply, grid.clone(), &Looks::new()) {
            // G3: the phone holds a shape tidy does not model. Nothing is written over it.
            Ok((now, _)) => {
                if let Some(why) = now.layout().read_only() {
                    return (drift, Err(AbortReason::ViewOnly(why.clone())));
                }
                self.before_canon = Some(canon(now.layout()));
                (drift, Ok(()))
            }
            Err(e) => (drift, Err(AbortReason::Unreadable(e))),
        }
    }

    fn plan(
        &mut self,
        grid: &Grid,
        inventory: &Inventory,
        book: &PinBook,
        reply: &RawReply,
    ) -> Result<Plan, AbortReason> {
        let kind = self.job.kind();
        let udid = self.p.udid.clone();
        let flags = self.p.flags;
        let session = self
            .job
            .session()
            .ok_or(AbortReason::Storage(Storage("backup")))?;
        let cx = WriteContext {
            source: Source::of(&udid, session),
            inventory,
            grid,
            flags: &flags,
        };
        let v = validate(session.layout(), &cx).map_err(AbortReason::Rejected)?;
        let p = build_payload(&v, inventory, self.host.page_ids).map_err(AbortReason::Payload)?;
        let target = session.layout().clone();
        let facts = facts_of(&p, inventory);
        let target_content = session.expected_content(&facts);
        let before = self.before_canon.as_ref().ok_or(AbortReason::PlanChanged)?;
        self.pins_only = *before == canon(&target);
        let pins = if book.settled(&target) {
            PinChange::None
        } else if self.pins_only {
            PinChange::Only
        } else {
            PinChange::WithLayout
        };
        debug_assert!(kind == WriteKind::Restore || session.base_reply().bytes() == reply.bytes());
        self.warnings = v.warnings().to_vec();
        self.facts = facts;
        self.payload = Some(p);
        self.target = Some(target);
        self.target_content = Some(target_content);
        let limits = session.target_limits();
        self.limits.clone_from(&limits);
        Ok(Plan { pins, kind, limits })
    }

    /// Refuse a write while an earlier journal is open or cannot be read, and a Restore whose
    /// offer is not open in its journal. A listed journal that reads empty vanished after the
    /// listing: no one knows what it held, so it counts as open.
    fn check_journals(&mut self) -> Result<(), AbortReason> {
        let j = self.stores.journals;
        let applies = j
            .applies(self.udid())
            .map_err(|error| self.store_failure(error, AbortReason::Unresolved))?;
        let mut unresolved = false;
        let mut offer_open = false;
        for apply in applies {
            let records = listed_records(j, self.udid(), &apply)
                .map_err(|error| self.store_failure(error, AbortReason::Unresolved))?;
            unresolved |= pending(&records).is_some();
            if let Job::Restore { offer, .. } = &self.job
                && apply == offer.source
            {
                offer_open = open_offer(&records).as_ref() == Some(&offer.open());
            }
        }
        if unresolved {
            return Err(AbortReason::Unresolved);
        }
        if matches!(self.job, Job::Restore { .. }) && !offer_open {
            return Err(AbortReason::OfferClosed);
        }
        Ok(())
    }

    /// A Restore that landed, or found the phone already restored, closes its offer. Under the
    /// lock: called right before it is released. A failure leaves the offer open (recovery
    /// offers it again) and is the report's store error, unless an earlier one is.
    fn decide(&mut self, o: &Outcome) {
        let Job::Restore { offer, .. } = &self.job else {
            return;
        };
        if !matches!(o, Outcome::Restored { .. } | Outcome::AlreadyApplied) {
            return;
        }
        let record = Record::Decided(Decision::Restored);
        if let Err(error) = self
            .stores
            .journals
            .append(&self.p.udid, &offer.source, &record)
            && self.store_error.is_none()
        {
            self.store_error = Some(error);
        }
    }

    fn save_backup(&mut self) -> Result<(), Storage> {
        let before = self.before.as_ref().ok_or(Storage("backup"))?;
        let id = self
            .stores
            .backups
            .save(&self.p.udid, before, (self.host.now)())
            .map_err(storage("backup"))?;
        self.backup = Some(id);
        Ok(())
    }

    fn journal(&mut self, mark: Mark) -> Result<(), Storage> {
        let (udid, id) = (&self.p.udid, &self.p.id);
        match mark {
            Mark::Intent => {
                let (Some(backup), Some(p), Some(before), Some(target), Some(grid)) = (
                    self.backup.clone(),
                    self.payload.as_ref(),
                    self.before.as_ref(),
                    self.target_content,
                    self.grid.as_ref(),
                ) else {
                    return Err(Storage("journal"));
                };
                let record = Record::Intent {
                    kind: self.job.kind(),
                    backup,
                    payload: *p.hash(),
                    before: before.content_digest(),
                    target,
                    grid: grid.digest(),
                    pins_only: self.pins_only,
                    limits: self.limits.clone(),
                    settle: self.p.cfg.settle_policy(),
                };
                self.stores.journals.begin(udid, id, &record)
            }
            // A store whose root changed or whose format is too old needs a human check.
            // Keep the intent open even if the original root is accessible again by now.
            Mark::End(_)
                if matches!(
                    self.store_error,
                    Some(
                        StoreError::RootChanged
                            | StoreError::Journal(tidy_core::JournalError::UnsupportedVersion(_))
                            | StoreError::Pins(tidy_core::PinBookError::UnsupportedVersion(_))
                    )
                ) =>
            {
                return Err(Storage("journal"));
            }
            Mark::End(e) => self.stores.journals.append(udid, id, &Record::End(e)),
        }
        .map_err(|error| self.store_failure(error, Storage("journal")))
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
        self.stores
            .pins
            .save(book)
            .map_err(|error| self.store_failure(error, Storage("pins")))
    }

    /// The look, checked again right before the send: `None` when the send may go out. The
    /// backup, the intent and the pin book were saved since the look, and another client of the
    /// phone may have read a change meanwhile.
    ///
    /// - The phone gave no answer since the reply the look planned from: its look is still the
    ///   last, with the same number. Else [`AbortReason::Drift`].
    /// - An apply: the draft is still the approved one, and its base is that reply. A Restore:
    ///   that reply is the state the human saw, and the backup is the content they approved.
    ///   Else [`AbortReason::Drift`] or [`AbortReason::PlanChanged`].
    fn recheck(&mut self) -> Option<AbortReason> {
        let Some(before) = self.before.clone() else {
            return Some(AbortReason::PlanChanged);
        };
        let look = self.dev.looks().look_of(&before);
        if look.is_none() || look != self.before_look {
            return Some(AbortReason::Drift);
        }
        let ok = match &mut self.job {
            Job::Apply { session, approved } => {
                session.base_reply().bytes() == before.bytes()
                    && intent(session.layout()) == intent(approved.layout())
            }
            Job::Restore { offer, session } => {
                if before.content_digest() != offer.seen {
                    return Some(AbortReason::Drift);
                }
                session
                    .as_ref()
                    .is_some_and(|s| s.base_reply().content_digest() == offer.backup_content)
            }
        };
        (!ok).then_some(AbortReason::PlanChanged)
    }

    /// Send once. A send past its deadline may have reached the phone: uncertain (G11).
    async fn send(&self) -> Sent {
        let Some(framed) = self.payload.as_ref().map(|p| p.framed().clone()) else {
            return Sent::NotSent;
        };
        let deadline = self.p.cfg.deadline + self.p.reply_wait;
        let call = self.dev.send_icon_state(&framed, self.p.reply_wait);
        match tokio::time::timeout(deadline, call).await {
            Ok(Ok(_)) => Sent::Flushed,
            Ok(Err(SendError::NotSent(_))) => Sent::NotSent,
            Ok(Err(SendError::Uncertain(_))) => Sent::Uncertain,
            Err(_) => {
                self.dev.looks().saw_other();
                Sent::Uncertain
            }
        }
    }

    /// Read and judge against the approved target. Keep the draft and its keys until the
    /// whole window proves the write landed.
    async fn read_back(&mut self, write: &Write, prior: &[Seen]) -> Seen {
        let Ok(grid) = self.call(Op::Metrics, self.dev.read_grid()).await else {
            return Seen::Unreadable;
        };
        let Ok(reply) = self.call(Op::IconState, self.dev.read_icon_state()).await else {
            return Seen::Unreadable;
        };
        let Some(before) = &self.before else {
            return Seen::Unreadable;
        };
        let Some(session) = self.job.session() else {
            return Seen::Unreadable;
        };
        let grid = Arc::new(grid);
        let Ok(verdict) =
            session.compare_readback(&reply, grid.clone(), before, &self.facts, &self.p.policy)
        else {
            return Seen::Unreadable;
        };

        let observed = seen(&verdict);
        let len = self.p.cfg.settle_policy().readbacks.get();
        if prior.len() + 1 == usize::from(len)
            && let Some(held) = verdict.held()
        {
            let mut reads = prior.to_vec();
            reads.push(observed.clone());
            let window = SettleWindow {
                kind: write.kind,
                len,
                pins_only: false,
                pins: PinStatus::Unknown,
                limits: &write.limits,
            };
            let (outcome, _) = judge(&window, &reads);
            if matches!(outcome, Outcome::Verified { .. } | Outcome::Restored { .. }) {
                if session
                    .readback_after_apply(&reply, grid.clone(), held)
                    .is_err()
                {
                    return Seen::Unreadable;
                }
                self.matched = true;
            }
        }
        self.newest = Some((reply, grid));
        self.difference = match verdict {
            Verdict::Mismatch(m) => m,
            _ => Vec::new(),
        };
        observed
    }

    /// The report. After a window that did not verify, the user's session takes the newest
    /// fresh reply and keeps its edits. The report keeps conflicts from this and from the look.
    fn finish(mut self, outcome: Outcome, effects: usize) -> Report {
        if let Job::Apply { session, .. } = &mut self.job
            && !self.matched
            && let Some((reply, grid)) = &self.newest
            && let Ok((_, c)) = session.reread_keeping_edits(reply, grid.clone())
        {
            self.conflicts.extend(c);
        }
        let changed = outcome == Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed));
        let restore = match (self.job, &self.backup, &self.newest) {
            _ if !changed => None,
            // A Restore that went wrong offers the same backup again, against the phone now.
            (Job::Restore { offer, .. }, _, Some((now, _))) => Some(RestoreOffer {
                seen: now.content_digest(),
                ..offer
            }),
            (Job::Apply { .. }, Some(backup), Some((now, _))) => {
                self.before.as_ref().map(|before| RestoreOffer {
                    udid: self.p.udid.clone(),
                    source: self.p.id.clone(),
                    backup: backup.clone(),
                    backup_content: before.content_digest(),
                    seen: now.content_digest(),
                    pins: self.book_before.clone(),
                })
            }
            _ => None,
        };
        if !changed {
            self.difference.clear();
        }
        // A page whose pins may not have landed (G13) has unknown cells too.
        let unknown = |pins: &PinStatus, p: &tidy_core::Page| {
            *pins == PinStatus::Unknown && !p.pins().is_empty()
        };
        let cells_not_claimed = match (&outcome, &self.target, &self.before_canon) {
            (Outcome::Verified { pins, .. }, Some(target), Some(before)) => {
                let keys = canon(target);
                target
                    .pages()
                    .iter()
                    .filter(|p| !p.is_empty())
                    .zip(keys.pages())
                    .enumerate()
                    .filter(|(_, (p, k))| {
                        (p.pins().is_empty() && before.pages().contains(k)) || unknown(pins, p)
                    })
                    .map(|(i, _)| i)
                    .collect()
            }
            (Outcome::Restored { pins, .. }, Some(target), _) => target
                .pages()
                .iter()
                .filter(|p| !p.is_empty())
                .enumerate()
                .filter(|(_, p)| p.pins().is_empty() || unknown(pins, p))
                .map(|(i, _)| i)
                .collect(),
            _ => Vec::new(),
        };
        Report {
            outcome,
            store_error: self.store_error,
            backup: self.backup,
            warnings: self.warnings,
            cells_not_claimed,
            effects,
            conflicts: self.conflicts,
            difference: self.difference,
            restore,
        }
    }
}

/// The known pins of the offer's book, on the backup's pages they match without ambiguity. A
/// pin the draft cannot take is left out: its page's cells stay unclaimed.
fn give_pins(s: &mut Session, book: Option<&PinBook>) {
    let Some(book) = book else {
        return;
    };
    for (_, pins) in book.reattach(s.layout()) {
        for (id, cell) in pins {
            let _ = s.pin(&ItemId::Display(id), cell);
        }
    }
}

/// What one recovery found for one journal: a pending apply it closed or left open, or an open
/// Restore offer.
#[derive(Debug, PartialEq, Eq)]
pub struct Recovered {
    pub apply: ApplyId,
    /// How the apply ended. For an open offer from an earlier run: `RecoveryRequired(Changed)`
    /// with the offer, or why there is none now (the phone could not be read, or another phone
    /// answered). `RecoveryRequired(Unreadable)` also when this recovery had no time left for
    /// the journal: the next recovery reads it.
    pub outcome: Outcome,
    /// Why the store could not read or close this journal, if a store call failed. A listed
    /// journal that vanished before it was read is `Io(NotFound)`: it needs a human.
    pub store_error: Option<StoreError>,
    /// The journal ends. `false`: it stays open (the phone did not answer, another phone did,
    /// the journal is corrupt or vanished, or recovery had no time left for it), and writes stay
    /// blocked.
    pub closed: bool,
    /// After [`Recovery::Changed`] of an apply: the Restore a human may approve, again on every
    /// recovery until a human decides it ([`restore`] or [`keep_current`]). Its pins are not
    /// known (the book before the write died with the process). Its `seen` is the phone now.
    pub offer: Option<RestoreOffer>,
}

/// Why recovery, or a decision on an offer, did not run.
#[derive(Debug, thiserror::Error)]
pub enum RecoverError {
    #[error("another apply holds the write lock")]
    LockBusy,
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The config is outside its bounds ([`ApplyConfig::check`]). Checked before the lock.
    #[error(transparent)]
    Config(ConfigError),
    /// The offer is not open in its journal any more: a human decided it.
    #[error("the Restore offer is not open")]
    OfferClosed,
}

/// The records of a journal the store listed. None means it vanished since the listing: an
/// error, never an empty journal.
fn listed_records(
    j: &dyn Journals,
    udid: &Udid,
    apply: &ApplyId,
) -> Result<Vec<Record>, StoreError> {
    let records = j.records(udid, apply)?;
    if records.is_empty() {
        return Err(StoreError::Io(std::io::ErrorKind::NotFound));
    }
    Ok(records)
}

impl RestoreOffer {
    /// The offer of a journal: its open offer, against the phone that holds `seen`.
    fn of_journal(udid: &Udid, source: &ApplyId, open: OpenOffer, seen: ContentDigest) -> Self {
        Self {
            udid: udid.clone(),
            source: source.clone(),
            backup: open.backup,
            backup_content: open.before,
            seen,
            pins: None,
        }
    }

    /// The offer as its journal holds it.
    fn open(&self) -> OpenOffer {
        OpenOffer {
            backup: self.backup.clone(),
            before: self.backup_content,
        }
    }
}

/// The human keeps the phone as it is: record the decision on the offer's journal, under the
/// phone's write lock. Nothing is sent. Recovery offers it no more.
/// [`RecoverError::OfferClosed`] when the offer is not open any more.
pub fn keep_current<B>(stores: &Stores<'_, B>, offer: RestoreOffer) -> Result<(), RecoverError> {
    let open = offer.open();
    let RestoreOffer { udid, source, .. } = offer;
    let _lock = stores
        .locks
        .try_lock(&udid)?
        .ok_or(RecoverError::LockBusy)?;
    let records = listed_records(stores.journals, &udid, &source)?;
    if open_offer(&records) != Some(open) {
        return Err(RecoverError::OfferClosed);
    }
    stores
        .journals
        .append(&udid, &source, &Record::Decided(Decision::Kept))?;
    Ok(())
}

/// Close every apply of `udid` that a crash cut short, by reading the phone (O§7), and offer
/// again every Restore offer no human decided yet. Never a write: a phone in neither state is a
/// [`FailKind::RecoveryRequired`] for a human, and an apply cut short is not sent again (G11).
///
/// The intent sets the read count and the wait before each read. A successful window has the
/// state before followed by only the target's exact content, or only the target throughout.
/// A window with only the state before closes as `NotApplied`. A failed read keeps the journal
/// open. Every device call uses `cfg`'s deadline. Recovery checks the phone's identity before
/// and after the window. An open offer takes one read of the phone now, for its `seen`.
/// The store cuts a torn last line before it appends the journal end.
///
/// `cfg` is checked before the lock ([`RecoverError::Config`]). One recovery holds the lock
/// for at most [`SettlePolicy::MAX_HOLD`]: before each journal it counts the longest that
/// journal can take ([`SettlePolicy::hold`] with `cfg`'s deadline, four calls for an open
/// offer), and a journal that does not fit any more waits for the next recovery. The first
/// journal always fits.
///
/// Every journal gets its own entry, also after a store error on another one: a journal that
/// cannot be read or closed (a changed root too, or one that vanished after the listing) is an
/// entry with its [`Recovered::store_error`], and the other journals keep their outcomes and
/// Restore offers. `Err` only when recovery could not start: the config, the lock, or the list
/// of journals.
pub async fn recover<D: Device, B: Backups>(
    dev: &D,
    stores: &Stores<'_, B>,
    udid: &Udid,
    cfg: &ApplyConfig,
) -> Result<Vec<Recovered>, RecoverError> {
    cfg.check().map_err(RecoverError::Config)?;
    let _lock = stores.locks.try_lock(udid)?.ok_or(RecoverError::LockBusy)?;
    let mut left = SettlePolicy::MAX_HOLD;
    let mut out = Vec::new();
    for apply in stores.journals.applies(udid)? {
        let records = match listed_records(stores.journals, udid, &apply) {
            Ok(records) => records,
            Err(error) => {
                out.push(Recovered {
                    apply,
                    outcome: Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable)),
                    store_error: Some(error),
                    closed: false,
                    offer: None,
                });
                continue;
            }
        };
        let (hold, closed) = match (pending(&records), open_offer(&records)) {
            (Some(p), _) => (p.settle.hold(cfg.deadline), false),
            (None, Some(_)) => (cfg.deadline * 4, true),
            (None, None) => continue,
        };
        let Some(rest) = left.checked_sub(hold) else {
            out.push(Recovered {
                apply,
                outcome: Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable)),
                store_error: None,
                closed,
                offer: None,
            });
            continue;
        };
        left = rest;
        let entry = match pending(&records) {
            Some(p) => close_pending(dev, stores, udid, apply, &p, cfg.deadline).await,
            None => offer_again(dev, udid, apply, &records, cfg.deadline).await,
        };
        out.push(entry);
    }
    Ok(out)
}

/// Read the phone over the intent's window and close the journal when the window decides it.
async fn close_pending<D: Device, B>(
    dev: &D,
    stores: &Stores<'_, B>,
    udid: &Udid,
    apply: ApplyId,
    p: &tidy_core::Pending,
    deadline: Duration,
) -> Recovered {
    let seen = observe(dev, udid, p.settle, deadline).await;
    let (outcome, close) = reconcile(p, &seen);
    let store_error = if close {
        stores
            .journals
            .append(udid, &apply, &Record::End(Ended::of(&outcome)))
            .err()
    } else {
        None
    };
    let closed = close && store_error.is_none();
    let offer = match (&outcome, &seen, p.kind) {
        (
            Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed)),
            Observed::Phone(reads),
            WriteKind::Apply,
        ) if closed => match reads.last() {
            Some(Readback::Read(now)) => Some(RestoreOffer::of_journal(
                udid,
                &apply,
                OpenOffer {
                    backup: p.backup.clone(),
                    before: p.before,
                },
                now.content,
            )),
            _ => None,
        },
        _ => None,
    };
    Recovered {
        apply,
        outcome,
        store_error,
        closed,
        offer,
    }
}

/// The open offer of an ended journal, against one read of the phone now.
async fn offer_again<D: Device>(
    dev: &D,
    udid: &Udid,
    apply: ApplyId,
    records: &[Record],
    deadline: Duration,
) -> Recovered {
    let once = SettlePolicy {
        readbacks: std::num::NonZeroU8::MIN,
        interval: Duration::ZERO,
    };
    let (outcome, offer) = match (
        observe(dev, udid, once, deadline).await,
        open_offer(records),
    ) {
        (Observed::Phone(reads), Some(open)) => match reads.as_slice() {
            [Readback::Read(now)] => (
                Outcome::Failed(FailKind::RecoveryRequired(Recovery::Changed)),
                Some(RestoreOffer::of_journal(udid, &apply, open, now.content)),
            ),
            _ => (
                Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable)),
                None,
            ),
        },
        (Observed::OtherDevice, _) => (Outcome::Failed(FailKind::DeviceChanged), None),
        _ => (
            Outcome::Failed(FailKind::RecoveryRequired(Recovery::Unreadable)),
            None,
        ),
    };
    Recovered {
        apply,
        outcome,
        store_error: None,
        closed: true,
        offer,
    }
}

/// The phone's content and grid over the whole settle window. A failed or superseded read
/// counts as unreadable. The next read still runs.
async fn observe<D: Device>(
    dev: &D,
    udid: &Udid,
    settle: SettlePolicy,
    deadline: Duration,
) -> Observed {
    if let Some(refusal) = recovery_identity_failure(dev, udid, deadline).await {
        return refusal;
    }
    let count = settle.readbacks.get();
    let mut reads = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        tokio::time::sleep(settle.interval).await;
        reads.push(observe_read(dev, deadline).await);
    }
    recovery_identity_failure(dev, udid, deadline)
        .await
        .unwrap_or(Observed::Phone(reads))
}

async fn recovery_identity_failure<D: Device>(
    dev: &D,
    udid: &Udid,
    deadline: Duration,
) -> Option<Observed> {
    match bounded(dev.looks(), deadline, Op::Identify, dev.identify()).await {
        Ok(u) if u.same_device(udid) && dev.info().udid.same_device(udid) => None,
        Ok(_) => Some(Observed::OtherDevice),
        Err(_) => Some(Observed::Unreadable),
    }
}

/// Read the grid first so the icon state is the last look.
async fn observe_read<D: Device>(dev: &D, deadline: Duration) -> Readback {
    let looks = dev.looks();
    let Ok(grid) = bounded(looks, deadline, Op::Metrics, dev.read_grid()).await else {
        return Readback::Unreadable;
    };
    match bounded(looks, deadline, Op::IconState, dev.read_icon_state()).await {
        Ok(reply) if error_envelope(&reply).is_none() && looks.look_of(&reply).is_some() => {
            Readback::Read(PhoneRead {
                content: reply.content_digest(),
                grid: grid.digest(),
            })
        }
        _ => Readback::Unreadable,
    }
}
