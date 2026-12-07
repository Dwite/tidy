//! The engine thread (O§12, "Async boundaries"): every device call runs here, never in a Rune
//! handler.
//!
//! The UI holds an [`EngineHandle`]. It sends a command over a channel and reads [`Event`]s that
//! wake Rune's `poll`. An apply takes the editing `Session` with it and hands it back with the
//! report, so the pure edits stay synchronous in the UI and only the runner needs the thread.
//!
//! [`Backend`] is the seam for real phones: today only the Demo phone exists.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use rune::Waker;
use tidy_core::{
    ApplyConfig, BackupId, Backups, BundleId, Device, DeviceError, DeviceInfo, HelperList,
    Inventory, Looks, Outcome, PageUuid, PhoneRead, PngBytes, PrivateText, RawInventory,
    RawMetrics, RawReply, ReadbackPolicy, Rebased, Session, Udid, WireFlags, decode_inventory,
    unended,
};
use tidy_engine::{
    ApplyId, ApplyRequest, Approval, Host, Journals, MemBackups, MemStore, RecoverError, Recovered,
    Report, RestoreOffer, RestoreRequest, SendError, Stores, WriteDevice,
};

use crate::demo::DemoPhone;

mod decide;

pub use decide::{DecideJob, Decided, DenyJob, Ran, Refused};

/// Where the phone comes from. Real devices join here: a USB phone needs `tidy-device` to
/// implement `WriteDevice` first (plan PR 10).
#[derive(Clone)]
pub enum Backend {
    /// The in-memory phone of `tidy-sim`.
    Demo(Arc<DemoPhone>),
}

impl Backend {
    /// The phone the editor reads and writes.
    #[must_use]
    pub fn udid(&self) -> &Udid {
        match self {
            Self::Demo(phone) => &phone.info().udid,
        }
    }
}

/// A step of an apply the user can watch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Identify the phone, read its grid and inventory.
    Checking,
    /// Read the Home Screen the plan starts from.
    Reading,
    /// Save the backup of what the phone shows now.
    BackingUp,
    /// Send the new layout.
    Sending,
    /// Read the phone again; `read` counts from 1.
    Verifying { read: u8 },
    /// Send the backup back, after the user approved a Restore.
    Restoring,
}

/// App names by bundle id, from the phone's inventory. Labels of text are private (G17).
pub type AppNames = HashMap<String, PrivateText>;

/// What the UI needs from the first read of a phone.
pub struct Loaded {
    pub session: Session,
    pub names: AppNames,
    /// The apps of the phone, for the check of a draft before Apply. `None` when the read failed.
    pub inventory: Option<Inventory>,
}

/// The first read failed. The text is fixed: a phone's error text never reaches the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LoadError {
    #[error("tidy could not read the Home Screen")]
    Device,
    #[error("tidy could not understand the Home Screen the phone sent")]
    Decode,
}

/// A write the user approved: the session whose draft is the target, and the approval made
/// when they clicked Apply ([`Approval::of`]): the phone, the draft and the phone state it was
/// planned on.
pub struct ApplyJob {
    pub session: Session,
    pub approved: Approval,
}

/// A Restore the user approved with a click.
pub struct RestoreJob {
    pub offer: RestoreOffer,
}

pub struct Applied {
    /// The apply's journal name: a Restore offer of this write names it as its source.
    pub id: ApplyId,
    pub session: Session,
    pub report: Report,
    /// When the backup of the report was saved.
    pub backup_at: Option<SystemTime>,
    /// The write's own journal has no end, or could not be read: only Check Phone closes it.
    pub journal_open: bool,
}

pub struct Restored {
    pub report: Report,
    pub backup_at: Option<SystemTime>,
    /// The Restore's own journal has no end, or could not be read. The offer it tried may
    /// still be open in its source's journal; it waits for Check Phone all the same.
    pub journal_open: bool,
}

pub struct Refreshed {
    pub session: Session,
    /// The read, with the edits and the undo steps the draft could not keep over it.
    pub loaded: Result<Rebased, LoadError>,
}

/// What one recovery left: the writes it closed, whether one stays open, and every Restore
/// offer the journals hold open. The journals are the only source of an offer: the app never
/// keeps one they do not hold.
pub struct Reconciled {
    /// A write stays open: recovery could not run (another writer holds the phone, or the store
    /// failed), or a journal stays pending. Writes wait for Check Phone.
    pub open: bool,
    /// How each write that was open before this recovery ended, oldest first, when its
    /// journal closed.
    pub closed: Vec<Closed>,
    /// The offers the journals hold open now, oldest first.
    pub offers: Vec<RestoreOffer>,
}

/// A write a recovery closed, and the phone state its outcome stands for.
pub struct Closed {
    pub outcome: Outcome,
    /// The state the outcome says the phone held at the end of the recovery's window, content
    /// and grid: the target after `Verified` or `Restored`, the state before after
    /// `NotApplied`, each on the write's grid (recovery judges every read on that grid only).
    /// `None` when the outcome names no state. A later read that shows another state, another
    /// grid included, makes the outcome history, not the phone's state.
    pub holds: Option<PhoneRead>,
}

/// Check Phone: the open writes closed by reading the phone, then the phone read again.
pub struct Checked {
    pub session: Session,
    pub reconciled: Reconciled,
    /// The read after recovery, with the edits and the undo steps it could not keep. On
    /// success the session's base is this read: the latest one.
    pub loaded: Result<Rebased, LoadError>,
}

/// Why "Keep What's on the Phone" was not recorded. Fixed words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeepError {
    /// The offer is not open any more: decided, or superseded by a later verified write.
    #[error("the Restore offer is not open any more")]
    Closed,
    /// Another write holds the phone's lock, or the store failed: nothing was recorded.
    #[error("tidy could not record the choice")]
    NotRecorded,
}

pub enum Event {
    Stage(Stage),
    Applied(Box<Applied>),
    Restored(Box<Restored>),
    Refreshed(Box<Refreshed>),
    Checked(Box<Checked>),
    /// The recovery at app start: offers the journals still hold, and writes left open.
    Recovered(Box<Reconciled>),
    /// The person kept the phone as it is.
    Kept(Result<(), KeepError>),
    /// The person approved a request the model filed: the write ended, or was refused.
    Decided(Box<Decided>),
    /// The person denied a request the model filed.
    Denied(Result<(), tidy_engine::ToolError>),
}

enum Command {
    Recover,
    Apply(ApplyJob),
    Restore(RestoreJob),
    Keep(RestoreOffer),
    Refresh(Session),
    Check(Session),
    Decide(DecideJob),
    Deny(DenyJob),
}

/// How the engine thread's clock runs: it builds the thread's tokio runtime.
///
/// The app runs on real time ([`Pace::real`]). A headless test passes a runtime on a paused
/// clock that jumps to the next timer whenever the engine waits (tokio's `start_paused`, from
/// its `test-util` feature), so a settle window takes no real time and every read and send
/// keeps its order. Only the test enables that feature: the app never builds such a runtime.
pub struct Pace(Box<dyn FnOnce() -> tokio::runtime::Runtime + Send>);

impl Pace {
    /// Real time: every wait of the settle window takes as long as it says.
    ///
    /// # Panics
    /// The runtime is built on the engine thread; it panics there when the OS refuses it.
    #[must_use]
    pub fn real() -> Self {
        Self::with(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("a current-thread runtime")
        })
    }

    /// The runtime `build` returns. It must run timers on the current thread.
    #[must_use]
    pub fn with(build: impl FnOnce() -> tokio::runtime::Runtime + Send + 'static) -> Self {
        Self(Box::new(build))
    }
}

/// How the Demo apply paces itself: the shortest settle window the engine accepts (two reads
/// over 6 s, `SettlePolicy::MIN_WINDOW`), so a person sees each step.
#[must_use]
pub fn demo_config() -> ApplyConfig {
    ApplyConfig {
        readbacks: 2,
        first_delay: Duration::from_secs(3),
        interval: Duration::from_secs(3),
        deadline: Duration::from_secs(5),
        force: false,
    }
}

/// Read a phone for the first time: grid, Home Screen and inventory.
pub async fn load<D: Device>(dev: &D) -> Result<Loaded, LoadError> {
    let grid = dev.read_grid().await.map_err(|_| LoadError::Device)?;
    let reply = dev.read_icon_state().await.map_err(|_| LoadError::Device)?;
    let (session, _notes) =
        Session::read(&reply, Arc::new(grid), dev.looks()).map_err(|_| LoadError::Decode)?;
    let inventory = match dev.read_inventory().await {
        Ok(raw) => decode_inventory(&raw, &HelperList::default()).ok(),
        Err(_) => None,
    };
    let names = inventory.as_ref().map_or_else(AppNames::new, |inv| {
        inv.iter()
            .map(|a| (a.bundle.as_str().to_owned(), a.name.clone()))
            .collect()
    });
    Ok(Loaded {
        session,
        names,
        inventory,
    })
}

/// Load the Demo phone before the first frame. The phone lives in memory, so this takes
/// microseconds; a real phone goes through [`EngineHandle::refresh`] instead.
///
/// # Panics
/// When the OS refuses to build a single-threaded runtime.
pub fn load_blocking(backend: &Backend) -> Result<Loaded, LoadError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a current-thread runtime");
    match backend {
        Backend::Demo(phone) => rt.block_on(load(phone.as_ref())),
    }
}

/// Sends events to the UI and wakes its `poll`.
#[derive(Clone)]
struct Notifier {
    events: Sender<Event>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl Notifier {
    fn send(&self, event: Event) {
        let _ = self.events.send(event);
        let waker = self
            .waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(wake) = waker {
            wake();
        }
    }

    fn stage(&self, stage: Stage) {
        self.send(Event::Stage(stage));
    }
}

/// The phone, with the steps of an apply reported as they start.
struct Watched<D> {
    inner: Arc<D>,
    notify: Notifier,
    sent: AtomicBool,
    reads_after_send: AtomicU8,
    restoring: AtomicBool,
}

impl<D: WriteDevice> Device for Watched<D> {
    fn info(&self) -> &DeviceInfo {
        self.inner.info()
    }

    fn looks(&self) -> &Looks {
        self.inner.looks()
    }

    async fn identify(&self) -> Result<Udid, DeviceError> {
        if !self.sent.load(Ordering::SeqCst) {
            self.notify.stage(Stage::Checking);
        }
        self.inner.identify().await
    }

    async fn read_icon_state(&self) -> Result<RawReply, DeviceError> {
        if self.sent.load(Ordering::SeqCst) {
            let read = self.reads_after_send.fetch_add(1, Ordering::SeqCst) + 1;
            self.notify.stage(Stage::Verifying { read });
        } else {
            self.notify.stage(Stage::Reading);
        }
        self.inner.read_icon_state().await
    }

    async fn read_inventory(&self) -> Result<RawInventory, DeviceError> {
        self.inner.read_inventory().await
    }

    async fn read_metrics(&self) -> Result<RawMetrics, DeviceError> {
        self.inner.read_metrics().await
    }

    async fn icon_png(&self, id: &BundleId) -> Result<Option<PngBytes>, DeviceError> {
        self.inner.icon_png(id).await
    }

    async fn wallpaper_png(&self) -> Result<Option<PngBytes>, DeviceError> {
        self.inner.wallpaper_png().await
    }
}

impl<D: WriteDevice> WriteDevice for Watched<D> {
    async fn send_icon_state(
        &self,
        framed: &Bytes,
        reply_wait: Duration,
    ) -> Result<Option<Bytes>, SendError> {
        self.notify.stage(if self.restoring.load(Ordering::SeqCst) {
            Stage::Restoring
        } else {
            Stage::Sending
        });
        self.sent.store(true, Ordering::SeqCst);
        self.reads_after_send.store(0, Ordering::SeqCst);
        self.inner.send_icon_state(framed, reply_wait).await
    }

    async fn reopen(&self) -> Result<Udid, DeviceError> {
        self.inner.reopen().await
    }
}

/// The backup store, with the save reported and its time kept for the sheet.
struct WatchedBackups {
    inner: MemBackups,
    notify: Notifier,
    saved: Mutex<HashMap<BackupId, SystemTime>>,
}

impl WatchedBackups {
    fn saved_at(&self, id: Option<&BackupId>) -> Option<SystemTime> {
        let saved = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
        id.and_then(|id| saved.get(id).copied())
    }
}

impl Backups for WatchedBackups {
    type Error = <MemBackups as Backups>::Error;

    fn save(&self, udid: &Udid, reply: &RawReply, at: SystemTime) -> Result<BackupId, Self::Error> {
        self.notify.stage(Stage::BackingUp);
        let id = self.inner.save(udid, reply, at)?;
        self.saved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.clone(), at);
        Ok(id)
    }

    fn load(&self, udid: &Udid, id: &BackupId) -> Result<RawReply, Self::Error> {
        self.inner.load(udid, id)
    }
}

/// A borrowed store is a store: the chat's [`HumanTools`](tidy_engine::HumanTools) take their
/// backups by value, and the engine thread keeps the one store for every write.
impl Backups for &WatchedBackups {
    type Error = <MemBackups as Backups>::Error;

    fn save(&self, udid: &Udid, reply: &RawReply, at: SystemTime) -> Result<BackupId, Self::Error> {
        (**self).save(udid, reply, at)
    }

    fn load(&self, udid: &Udid, id: &BackupId) -> Result<RawReply, Self::Error> {
        (**self).load(udid, id)
    }
}

static NEXT_APPLY: AtomicU64 = AtomicU64::new(1);

fn next_apply_id() -> ApplyId {
    ApplyId::parse(&format!(
        "apply-{}",
        NEXT_APPLY.fetch_add(1, Ordering::Relaxed)
    ))
    .expect("a counter is a valid apply id")
}

static NEXT_PAGE: AtomicU64 = AtomicU64::new(1);

/// Page ids for new pages: random version 4 UUIDs, so no two writes reuse one. Should the OS
/// give no random bytes, a counter that never restarts in this process stands in.
fn page_ids() -> impl FnMut() -> PageUuid + Send {
    || {
        let mut b = [0u8; 16];
        if getrandom::fill(&mut b).is_err() {
            b[..8].copy_from_slice(&NEXT_PAGE.fetch_add(1, Ordering::Relaxed).to_be_bytes());
            b[8..].copy_from_slice(b"tidy-app");
        }
        b[6] = (b[6] & 0x0F) | 0x40;
        b[8] = (b[8] & 0x3F) | 0x80;
        let hex = b.iter().fold(String::with_capacity(32), |mut out, x| {
            let _ = write!(out, "{x:02X}");
            out
        });
        PageUuid::parse(&format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        ))
        .expect("a valid UUID")
    }
}

/// The UI's side of the engine thread.
pub struct EngineHandle {
    commands: Sender<Command>,
    events: Receiver<Event>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl EngineHandle {
    /// Start the thread for `backend`, with its journals, lock and pin book in `store`,
    /// applying with `config` on a clock that runs at `pace`. The thread first runs a recovery
    /// ([`Event::Recovered`]): the Restore offers the journals hold, and writes a crash left
    /// open.
    ///
    /// The Demo's store is in memory: a restart of the app forgets its journals, and with them
    /// any open Restore offer. That is right for the Demo, whose phone starts again from its
    /// seed: an offer of the last run names a state that phone no longer holds.
    ///
    /// # Panics
    /// When the OS refuses to start a thread.
    #[must_use]
    pub fn spawn(backend: Backend, store: MemStore, config: ApplyConfig, pace: Pace) -> Self {
        let (commands, command_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let waker = Arc::new(Mutex::new(None));
        let notify = Notifier {
            events: event_tx,
            waker: waker.clone(),
        };
        std::thread::Builder::new()
            .name("tidy-engine".to_owned())
            .spawn(move || match backend {
                Backend::Demo(phone) => run(&phone, &store, &config, pace, &notify, &command_rx),
            })
            .expect("the engine thread starts");
        let _ = commands.send(Command::Recover);
        Self {
            commands,
            events,
            waker,
        }
    }

    /// The window's waker, from Rune's `setup`.
    pub fn set_waker(&self, waker: Waker) {
        *self.waker.lock().unwrap_or_else(PoisonError::into_inner) = Some(waker);
    }

    pub fn apply(&self, job: ApplyJob) {
        let _ = self.commands.send(Command::Apply(job));
    }

    pub fn restore(&self, job: RestoreJob) {
        let _ = self.commands.send(Command::Restore(job));
    }

    /// Record that the person keeps the phone as it is: the offer closes ([`Event::Kept`]).
    pub fn keep(&self, offer: RestoreOffer) {
        let _ = self.commands.send(Command::Keep(offer));
    }

    /// Read the phone again into `session` after a Restore, keeping its edits.
    pub fn refresh(&self, session: Session) {
        let _ = self.commands.send(Command::Refresh(session));
    }

    /// Close any write left open by reading the phone (never a write), then read it again into
    /// `session`, keeping the edits.
    pub fn check(&self, session: Session) {
        let _ = self.commands.send(Command::Check(session));
    }

    /// The person approved a request the model filed ([`Event::Decided`]).
    pub fn decide(&self, job: DecideJob) {
        let _ = self.commands.send(Command::Decide(job));
    }

    /// The person denied a request the model filed ([`Event::Denied`]).
    pub fn deny(&self, job: DenyJob) {
        let _ = self.commands.send(Command::Deny(job));
    }

    /// The next event, if one is ready.
    pub fn try_event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }
}

fn run(
    phone: &Arc<DemoPhone>,
    store: &MemStore,
    config: &ApplyConfig,
    pace: Pace,
    notify: &Notifier,
    rx: &Receiver<Command>,
) {
    let rt = (pace.0)();
    let backups = WatchedBackups {
        inner: MemBackups::new(),
        notify: notify.clone(),
        saved: Mutex::new(HashMap::new()),
    };
    while let Ok(command) = rx.recv() {
        let watched = Watched {
            inner: phone.clone(),
            notify: notify.clone(),
            sent: AtomicBool::new(false),
            reads_after_send: AtomicU8::new(0),
            restoring: AtomicBool::new(matches!(command, Command::Restore(_))),
        };
        let stores = Stores::new(&backups, store);
        match command {
            Command::Recover => {
                let udid = watched.info().udid.clone();
                let reconciled = rt.block_on(reconcile(&watched, store, &stores, &udid, config));
                notify.send(Event::Recovered(Box::new(reconciled)));
            }
            Command::Keep(offer) => {
                let kept = tidy_engine::keep_current(&stores, offer).map_err(|e| match e {
                    RecoverError::OfferClosed => KeepError::Closed,
                    _ => KeepError::NotRecorded,
                });
                notify.send(Event::Kept(kept));
            }
            Command::Apply(job) => {
                let mut applied = rt.block_on(apply_one(&watched, &backups, &stores, config, job));
                applied.journal_open = journal_open(store, &watched.info().udid, &applied.id);
                notify.send(Event::Applied(Box::new(applied)));
            }
            Command::Restore(job) => {
                let id = next_apply_id();
                let mut restored = rt.block_on(restore_one(
                    &watched,
                    &backups,
                    &stores,
                    config,
                    id.clone(),
                    job,
                ));
                restored.journal_open = journal_open(store, &watched.info().udid, &id);
                notify.send(Event::Restored(Box::new(restored)));
            }
            Command::Refresh(session) => {
                let refreshed = rt.block_on(refresh_one(&watched, session));
                notify.send(Event::Refreshed(Box::new(refreshed)));
            }
            Command::Check(session) => {
                let checked = rt.block_on(check_one(&watched, store, &stores, config, session));
                notify.send(Event::Checked(Box::new(checked)));
            }
            Command::Decide(job) => {
                let watched = Arc::new(watched);
                let decided =
                    rt.block_on(decide::decide_one(&watched, &backups, store, config, job));
                notify.send(Event::Decided(Box::new(decided)));
            }
            Command::Deny(job) => {
                let watched = Arc::new(watched);
                let denied = decide::deny_one(&watched, &backups, store, config, job);
                notify.send(Event::Denied(denied));
            }
        }
    }
}

/// Whether the journal `id` is open: it has an intent and no end (pending, or closing with an
/// `ending` line and no end), or it cannot be read. A write that never began a journal (refused
/// before its intent) has none, and is not open.
fn journal_open(journals: &dyn Journals, udid: &Udid, id: &ApplyId) -> bool {
    journals
        .records(udid, id)
        .map_or(true, |records| unended(&records).is_some())
}

async fn apply_one<D: WriteDevice>(
    dev: &Watched<D>,
    backups: &WatchedBackups,
    stores: &Stores<'_, WatchedBackups>,
    config: &ApplyConfig,
    job: ApplyJob,
) -> Applied {
    let ApplyJob {
        mut session,
        approved,
    } = job;
    let mut ids = page_ids();
    let now = SystemTime::now;
    let id = next_apply_id();
    let report = tidy_engine::apply(
        dev,
        stores,
        ApplyRequest {
            id: id.clone(),
            udid: dev.info().udid.clone(),
            session: &mut session,
            approved,
            flags: WireFlags::default(),
            policy: ReadbackPolicy::default(),
            helpers: HelperList::default(),
            config: *config,
            reply_wait: Duration::from_secs(3),
        },
        Host {
            page_ids: &mut ids,
            now: &now,
            stop_after: None,
        },
    )
    .await
    .expect("no stop was asked");
    let backup_at = backups.saved_at(report.backup.as_ref());
    Applied {
        id,
        session,
        report,
        backup_at,
        journal_open: true,
    }
}

async fn restore_one<D: WriteDevice>(
    dev: &Watched<D>,
    backups: &WatchedBackups,
    stores: &Stores<'_, WatchedBackups>,
    config: &ApplyConfig,
    id: ApplyId,
    job: RestoreJob,
) -> Restored {
    let mut ids = page_ids();
    let now = SystemTime::now;
    let report = tidy_engine::restore(
        dev,
        stores,
        RestoreRequest {
            id,
            offer: job.offer,
            flags: WireFlags::default(),
            policy: ReadbackPolicy::default(),
            helpers: HelperList::default(),
            config: *config,
            reply_wait: Duration::from_secs(3),
        },
        Host {
            page_ids: &mut ids,
            now: &now,
            stop_after: None,
        },
    )
    .await
    .expect("no stop was asked");
    let backup_at = backups.saved_at(report.backup.as_ref());
    Restored {
        report,
        backup_at,
        journal_open: true,
    }
}

/// Run a recovery and sort what it found for the app. Each journal open before it, pending or
/// closing, names the state its outcome stands for, from its intent: a content on the write's
/// grid. Recovery finishes a closing journal with the end it fixed, and that result shows too.
async fn reconcile<D: WriteDevice>(
    dev: &Watched<D>,
    journals: &dyn Journals,
    stores: &Stores<'_, WatchedBackups>,
    udid: &Udid,
    config: &ApplyConfig,
) -> Reconciled {
    let was_open: HashMap<ApplyId, (PhoneRead, PhoneRead)> = journals
        .applies(udid)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| {
            let p = unended(&journals.records(udid, &id).ok()?)?;
            let on_grid = |content| PhoneRead {
                content,
                grid: p.grid,
            };
            Some((id, (on_grid(p.before), on_grid(p.target))))
        })
        .collect();
    let Ok(recovered) = tidy_engine::recover(dev, stores, udid, config).await else {
        return Reconciled {
            open: true,
            closed: Vec::new(),
            offers: Vec::new(),
        };
    };
    let open = recovered.iter().any(|r| !r.closed);
    let mut closed = Vec::new();
    let mut offers = Vec::new();
    for Recovered {
        apply,
        outcome,
        closed: ended,
        offer,
        ..
    } in recovered
    {
        if let (true, Some(&(before, target))) = (ended, was_open.get(&apply)) {
            let holds = match outcome {
                Outcome::Verified { .. } | Outcome::Restored { .. } => Some(target),
                Outcome::NotApplied => Some(before),
                _ => None,
            };
            closed.push(Closed { outcome, holds });
        }
        offers.extend(offer);
    }
    Reconciled {
        open,
        closed,
        offers,
    }
}

async fn check_one<D: WriteDevice>(
    dev: &Watched<D>,
    journals: &dyn Journals,
    stores: &Stores<'_, WatchedBackups>,
    config: &ApplyConfig,
    mut session: Session,
) -> Checked {
    let udid = dev.info().udid.clone();
    let reconciled = reconcile(dev, journals, stores, &udid, config).await;
    let loaded = async {
        let grid = dev.read_grid().await.map_err(|_| LoadError::Device)?;
        let reply = dev.read_icon_state().await.map_err(|_| LoadError::Device)?;
        session
            .reread_keeping_edits(&reply, Arc::new(grid))
            .map_err(|_| LoadError::Decode)
    }
    .await;
    Checked {
        session,
        reconciled,
        loaded,
    }
}

/// Read the phone again after a Restore, keeping the draft's edits: a Restore the engine
/// refused sent nothing, and the edits the person made since the offer stay theirs.
async fn refresh_one<D: WriteDevice>(dev: &Watched<D>, mut session: Session) -> Refreshed {
    let loaded = async {
        let grid = dev.read_grid().await.map_err(|_| LoadError::Device)?;
        let reply = dev.read_icon_state().await.map_err(|_| LoadError::Device)?;
        session
            .reread_keeping_edits(&reply, Arc::new(grid))
            .map_err(|_| LoadError::Decode)
    }
    .await;
    Refreshed { session, loaded }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{journal_open, page_ids};
    use tidy_core::{
        ApplyConfig, BackupId, ContentDigest, Ended, GridDigest, Record, Udid, WriteKind,
    };
    use tidy_engine::{ApplyId, MemStore};

    #[test]
    fn page_ids_of_two_applies_never_repeat() {
        let mut seen = HashSet::new();
        for _ in 0..2 {
            let mut next = page_ids();
            for _ in 0..3 {
                let id = next();
                assert!(seen.insert(id.as_str().to_owned()), "a page id came twice");
            }
        }
    }

    /// P2-a (r4): a journal with an `ending` line and no end is open: its end is fixed but not
    /// written, so no new write may start until Check Phone finishes it.
    #[test]
    fn a_journal_with_an_ending_and_no_end_is_open() {
        let udid = Udid::parse("00000000-0000000000000001").expect("a udid");
        let id = ApplyId::parse("apply-1").expect("an id");
        let intent = Record::Intent {
            kind: WriteKind::Apply,
            source: None,
            backup: BackupId::parse("b").expect("a backup id"),
            payload: [3; 32],
            before: ContentDigest::from_hex(&"01".repeat(32)).expect("hex"),
            target: ContentDigest::from_hex(&"02".repeat(32)).expect("hex"),
            grid: GridDigest::from_hex(&"05".repeat(32)).expect("hex"),
            pins_only: false,
            limits: Vec::new(),
            settle: ApplyConfig::default().settle_policy(),
        };
        let store = MemStore::new();
        for (tail, open) in [
            (Vec::new(), true),
            (vec![Record::Ending(Ended::Verified)], true),
            (
                vec![
                    Record::Ending(Ended::Verified),
                    Record::End(Ended::Verified),
                ],
                false,
            ),
        ] {
            let text: String = std::iter::once(&intent)
                .chain(&tail)
                .map(Record::encode)
                .collect();
            store.set_journal_bytes(&udid, &id, text.into_bytes());
            assert_eq!(journal_open(&store, &udid, &id), open, "{tail:?}");
        }
    }
}
