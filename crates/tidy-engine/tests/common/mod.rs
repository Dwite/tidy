//! A phone for the engine tests: the fake SpringBoard of `tidy-sim` behind the `Device` and
//! `WriteDevice` ports, with fault scripts and hooks that play another writer or a SpringBoard
//! side effect. Synthetic data only (P40).
//!
//! The sim imports nothing from core. This file connects them: the sim's bytes go to core's
//! decoders, and every answer is recorded in the phone's `Looks`, as a real device does.
#![allow(dead_code, clippy::unused_async_trait_impl)]

pub mod env;

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use tidy_core::{
    ApplyConfig, Backups, BundleId, Detail, Device, DeviceError, DeviceInfo, HelperList, ItemId,
    Layout, Looks, Op, PageUuid, PngBytes, RawInventory, RawMessage, RawMetrics, RawReply,
    ReadbackPolicy, Record, Session, Tile, Transport, Udid, WireFlags,
};
use tidy_engine::{
    ApplyId, ApplyRequest, Host, Journals, Locks, MemBackups, MemStore, PinLedger, Recovered,
    Report, RestoreOffer, RestoreRequest, SendError, Stopped, StoreError, Stores, WriteDevice,
    WriteLock,
};
use tidy_sim::{Faults, LookupOptions, Quirks, SbState, SimDevice, SimSession, Slot};

/// Something that changes the phone at a hook point.
pub type Change = Box<dyn FnMut(&mut SimDevice) + Send>;

/// Hooks a test sets on the phone. Each fires once.
#[derive(Default)]
pub struct Hooks {
    /// Right after the n-th send (from 1) applied.
    pub after_send: Vec<(usize, Change)>,
    /// Right before the n-th icon-state read (from 1).
    pub before_read: Vec<(usize, Change)>,
    /// Right after the n-th icon-state read (from 1) answered: the phone changes, and another
    /// client of the phone sees it, so that answer is no longer the phone's last.
    pub after_read: Vec<(usize, Change)>,
    /// These icon-state reads (from 1) never answer.
    pub stall_reads: Vec<usize>,
    /// A stalled read before the adapter records an answer.
    pub silent_stall_reads: Vec<usize>,
    /// These sends (from 1) apply on the phone and then never answer.
    pub stall_sends_applied: Vec<usize>,
    /// These sends (from 1) never answer, and the phone keeps its state.
    pub stall_sends_lost: Vec<usize>,
    /// The next identify calls never answer.
    pub stall_identify: u8,
    /// The next n sends never connect: nothing leaves.
    pub not_sent: u8,
    /// These send calls (from 1, counting every call) never connect.
    pub not_sent_at: Vec<usize>,
    /// The next metrics reads fail.
    pub metrics_fail: u8,
    /// The next identify calls fail.
    pub identify_fail: u8,
    /// The next inventory reads fail.
    pub inventory_fail: u8,
    /// These sends (from 1) apply on the phone, then report an unknown outcome, as a link
    /// that dropped after the bytes left.
    pub uncertain: Vec<usize>,
    /// These sends (from 1) are lost: the phone keeps its state, and the outcome is unknown.
    pub lost: Vec<usize>,
    /// From this icon-state read on (from 1), the reply carries a top-level entry tidy does not
    /// model, as a SpringBoard of a newer iOS might: it decodes view-only (G3).
    pub unknown_top_level_from: Option<usize>,
}

pub struct SimPhone {
    sim: Mutex<SimSession<Faults>>,
    info: DeviceInfo,
    looks: Looks,
    hooks: Mutex<Hooks>,
    reads: AtomicU64,
    sends: AtomicU64,
}

fn transport(e: impl std::fmt::Display) -> DeviceError {
    DeviceError::Transport(Detail::new(e.to_string()))
}

impl SimPhone {
    pub fn new(state: SbState, quirks: Quirks) -> Self {
        Self::with_faults(state, quirks, Faults::none())
    }

    pub fn with_faults(state: SbState, quirks: Quirks, faults: Faults) -> Self {
        let dev = SimDevice::new(state, quirks);
        let udid = Udid::parse(dev.udid()).expect("the sim UDID parses");
        Self {
            sim: Mutex::new(SimSession::new(dev, faults)),
            info: DeviceInfo {
                udid,
                transport: Transport::Usb,
            },
            looks: Looks::new(),
            hooks: Mutex::new(Hooks::default()),
            reads: AtomicU64::new(0),
            sends: AtomicU64::new(0),
        }
    }

    pub fn sim(&self) -> MutexGuard<'_, SimSession<Faults>> {
        self.sim.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn hooks(&self) -> MutexGuard<'_, Hooks> {
        self.hooks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn udid(&self) -> Udid {
        self.info.udid.clone()
    }

    /// Icon-state reads asked of this phone.
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::SeqCst)
    }

    /// `setIconState` commands that reached the phone (the sim's own log).
    pub fn sends(&self) -> usize {
        self.sim().sends()
    }

    /// Send calls the runner made, whether or not they reached the phone.
    pub fn send_calls(&self) -> u64 {
        self.sends.load(Ordering::SeqCst)
    }

    /// Another client of the phone reads it now and the device records that answer: every
    /// earlier reply is no longer the phone's last. No hook fires, and the read count stays.
    pub fn peek(&self) -> RawReply {
        let bytes = self
            .read(SimSession::get_icon_state)
            .expect("the sim answers");
        let r = RawReply::parse(Bytes::from(bytes)).expect("a plist");
        self.looks.saw(&r);
        r
    }

    /// The phone as the sim holds it: dock ids and page ids, in order. Independent of core.
    pub fn shape(&self) -> Shape {
        shape(self.sim().device().state())
    }

    fn fire(list: &mut Vec<(usize, Change)>, n: usize, dev: &mut SimDevice) {
        let mut i = 0;
        while i < list.len() {
            if list[i].0 == n {
                let (_, mut f) = list.remove(i);
                f(dev);
            } else {
                i += 1;
            }
        }
    }

    fn read<T>(
        &self,
        run: impl FnOnce(&mut SimSession<Faults>, tidy_sim::ConnId) -> Result<T, tidy_sim::SessionError>,
    ) -> Result<T, DeviceError> {
        let mut sim = self.sim();
        let conn = sim.connect().map_err(transport)?;
        let got = run(&mut sim, conn);
        sim.close(conn);
        got.map_err(transport)
    }
}

/// The phone's dock and pages as id lists: what the sim holds, read with the sim's model only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shape {
    pub dock: Vec<String>,
    pub pages: Vec<Vec<String>>,
}

pub fn shape(s: &SbState) -> Shape {
    Shape {
        dock: s.dock.iter().map(|i| i.id.clone()).collect(),
        pages: s.page_ids().into_iter().filter(|p| !p.is_empty()).collect(),
    }
}

impl Device for SimPhone {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn looks(&self) -> &Looks {
        &self.looks
    }

    async fn identify(&self) -> Result<Udid, DeviceError> {
        self.looks.saw_other();
        let stall = {
            let mut h = self.hooks();
            if h.identify_fail > 0 {
                h.identify_fail -= 1;
                return Err(DeviceError::Timeout(Op::Identify));
            }
            let stall = h.stall_identify > 0;
            h.stall_identify = h.stall_identify.saturating_sub(1);
            stall
        };
        if stall {
            return std::future::pending().await;
        }
        let u = self.sim().identify().map_err(transport)?;
        Udid::parse(&u).map_err(|_| DeviceError::Protocol("bad udid"))
    }

    async fn read_icon_state(&self) -> Result<RawReply, DeviceError> {
        let n = usize::try_from(self.reads.fetch_add(1, Ordering::SeqCst) + 1).unwrap();
        let (silent_stall, stall) = {
            let mut h = self.hooks();
            let mut sim = self.sim();
            Self::fire(&mut h.before_read, n, sim.device_mut());
            (
                h.silent_stall_reads.contains(&n),
                h.stall_reads.contains(&n),
            )
        };
        if silent_stall {
            return std::future::pending().await;
        }
        if stall {
            self.looks.saw_other();
            return std::future::pending().await;
        }
        let extra = self
            .hooks()
            .unknown_top_level_from
            .is_some_and(|from| n >= from);
        let got = self
            .read(SimSession::get_icon_state)
            .map(|b| if extra { with_unknown_top_level(&b) } else { b });
        let got = match got.and_then(|b| {
            RawReply::parse(Bytes::from(b)).map_err(|_| DeviceError::Protocol("not a plist"))
        }) {
            Ok(r) => {
                self.looks.saw(&r);
                Ok(r)
            }
            Err(e) => {
                self.looks.saw_other();
                Err(e)
            }
        };
        let mut h = self.hooks();
        if h.after_read.iter().any(|(at, _)| *at == n) {
            let mut sim = self.sim();
            Self::fire(&mut h.after_read, n, sim.device_mut());
            self.looks.saw_other();
        }
        got
    }

    async fn read_inventory(&self) -> Result<RawInventory, DeviceError> {
        self.looks.saw_other();
        {
            let mut h = self.hooks();
            if h.inventory_fail > 0 {
                h.inventory_fail -= 1;
                return Err(DeviceError::Timeout(Op::Inventory));
            }
        }
        let bytes = self.read(|s, c| s.lookup(c, &LookupOptions::for_write()))?;
        let m = RawMessage::parse(Bytes::from(bytes))
            .map_err(|_| DeviceError::Protocol("not a plist"))?;
        RawInventory::new(m.clone(), &m).map_err(DeviceError::Inventory)
    }

    async fn read_metrics(&self) -> Result<RawMetrics, DeviceError> {
        self.looks.saw_other();
        {
            let mut h = self.hooks();
            if h.metrics_fail > 0 {
                h.metrics_fail -= 1;
                return Err(DeviceError::Timeout(Op::Metrics));
            }
        }
        let bytes = self.read(SimSession::metrics)?;
        let r = RawReply::parse(Bytes::from(bytes))
            .map_err(|_| DeviceError::Protocol("not a plist"))?;
        Ok(RawMetrics::new(r))
    }

    async fn icon_png(&self, _id: &BundleId) -> Result<Option<PngBytes>, DeviceError> {
        Ok(None)
    }

    async fn wallpaper_png(&self) -> Result<Option<PngBytes>, DeviceError> {
        Ok(None)
    }
}

impl WriteDevice for SimPhone {
    async fn send_icon_state(
        &self,
        framed: &Bytes,
        _reply_wait: Duration,
    ) -> Result<Option<Bytes>, SendError> {
        let n = usize::try_from(self.sends.fetch_add(1, Ordering::SeqCst) + 1).unwrap();
        {
            let mut h = self.hooks();
            if h.not_sent > 0 || h.not_sent_at.contains(&n) {
                h.not_sent = h.not_sent.saturating_sub(1);
                return Err(SendError::NotSent(DeviceError::Gone));
            }
        }
        let stall = {
            let h = self.hooks();
            if h.stall_sends_lost.contains(&n) {
                Some(false)
            } else if h.stall_sends_applied.contains(&n) {
                Some(true)
            } else {
                None
            }
        };
        if let Some(applied) = stall {
            self.looks.saw_other();
            if applied {
                let mut sim = self.sim();
                let conn = sim.connect().expect("the sim connects");
                let _ = sim.set_icon_state(conn, framed);
                sim.close(conn);
            }
            return std::future::pending().await;
        }
        let mut sim = self.sim();
        let conn = sim
            .connect()
            .map_err(|e| SendError::NotSent(transport(e)))?;
        self.looks.saw_other();
        let lost = self.hooks().lost.contains(&n);
        let kept = lost.then(|| sim.device().state().clone());
        let sent = sim.set_icon_state(conn, framed);
        if let Some(state) = kept {
            *sim.device_mut().state_mut() = state;
        }
        let uncertain = {
            let mut h = self.hooks();
            Self::fire(&mut h.after_send, n, sim.device_mut());
            lost || h.uncertain.contains(&n)
        };
        if let Err(e) = sent {
            return Err(SendError::Uncertain(transport(e)));
        }
        if uncertain {
            sim.close(conn);
            return Err(SendError::Uncertain(DeviceError::Gone));
        }
        let reply = sim.wait_reply(conn, 3);
        sim.close(conn);
        match reply {
            Ok(r) => Ok(r.map(Bytes::from)),
            Err(e) => Err(SendError::Uncertain(transport(e))),
        }
    }

    async fn reopen(&self) -> Result<Udid, DeviceError> {
        self.looks.saw_other();
        let u = self.sim().reopen().map_err(transport)?;
        Udid::parse(&u).map_err(|_| DeviceError::Protocol("bad udid"))
    }
}

/// `bytes` (a list-form reply) with one more top-level entry: a string, which no list form holds.
fn with_unknown_top_level(bytes: &[u8]) -> Vec<u8> {
    let mut v = plist::Value::from_reader(std::io::Cursor::new(bytes)).expect("a plist");
    v.as_array_mut()
        .expect("the list form")
        .push(plist::Value::String("a newer kind of entry".into()));
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).expect("encodes");
    out
}

/// A backup store that runs `on_save` once, right after the first backup it saves: another
/// client of the phone acts while the apply prepares its send.
pub struct HookedBackups<'a> {
    pub inner: MemBackups,
    pub on_save: Mutex<Option<Box<dyn FnOnce() + Send + 'a>>>,
}

impl<'a> HookedBackups<'a> {
    pub fn new(inner: MemBackups, on_save: impl FnOnce() + Send + 'a) -> Self {
        Self {
            inner,
            on_save: Mutex::new(Some(Box::new(on_save))),
        }
    }
}

impl Backups for HookedBackups<'_> {
    type Error = tidy_engine::NoBackup;

    fn save(
        &self,
        udid: &Udid,
        reply: &RawReply,
        at: SystemTime,
    ) -> Result<tidy_core::BackupId, Self::Error> {
        let id = self.inner.save(udid, reply, at)?;
        let hook = self
            .on_save
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(f) = hook {
            f();
        }
        Ok(id)
    }

    fn load(&self, udid: &Udid, id: &tidy_core::BackupId) -> Result<RawReply, Self::Error> {
        self.inner.load(udid, id)
    }
}

/// Apply the session's draft as approved, on `stores`.
pub async fn apply_on<B: Backups>(
    p: &SimPhone,
    stores: &Stores<'_, B>,
    s: &mut Session,
    cfg: ApplyConfig,
) -> Report {
    let approved = tidy_engine::Approval::of(&p.udid(), s);
    let mut ids = uuids();
    let now = || UNIX_EPOCH + Duration::from_hours(500_000);
    tidy_engine::apply(
        p,
        stores,
        ApplyRequest {
            id: apply_id(),
            udid: p.udid(),
            session: s,
            approved,
            flags: WireFlags::default(),
            policy: ReadbackPolicy::default(),
            helpers: HelperList::default(),
            config: cfg,
            reply_wait: Duration::from_secs(3),
        },
        Host {
            page_ids: &mut ids,
            now: &now,
            stop_after: None,
        },
    )
    .await
    .expect("no stop was asked")
}

/// The Restore a human approved, on `stores`.
pub async fn restore_on<B: Backups>(
    p: &SimPhone,
    stores: &Stores<'_, B>,
    offer: RestoreOffer,
    cfg: ApplyConfig,
) -> Report {
    let mut ids = uuids();
    let now = || UNIX_EPOCH + Duration::from_hours(500_001);
    tidy_engine::restore(
        p,
        stores,
        RestoreRequest {
            id: apply_id(),
            offer,
            flags: WireFlags::default(),
            policy: ReadbackPolicy::default(),
            helpers: HelperList::default(),
            config: cfg,
            reply_wait: Duration::from_secs(3),
        },
        Host {
            page_ids: &mut ids,
            now: &now,
            stop_after: None,
        },
    )
    .await
    .expect("no stop was asked")
}

// ---- fixtures ---------------------------------------------------------------------------------

/// `state` with each widget-like item on a page of its own, after the page it was on. Validation
/// refuses a page with a widget beside any other item (K8).
pub fn widgets_alone(mut state: SbState) -> SbState {
    let mut pages = Vec::new();
    for mut page in std::mem::take(&mut state.pages) {
        let (widgets, rest): (Vec<Slot>, Vec<Slot>) =
            page.slots.into_iter().partition(|s| s.icon.is_widget());
        page.slots = rest;
        page.pins
            .retain(|id, _| page.slots.iter().any(|s| &s.icon.id == id));
        if !page.slots.is_empty() {
            pages.push(page);
        }
        for w in widgets {
            pages.push(tidy_sim::fixture::packed_page(&mut state, vec![w.icon]));
        }
    }
    state.pages = pages;
    state
}

/// The Demo phone, widgets alone, on `quirks`, with the fake UDID `udid`.
pub fn phone_with_udid(quirks: Quirks, udid: &str) -> SimPhone {
    let mut state = widgets_alone(tidy_sim::fixture::demo());
    udid.clone_into(&mut state.udid);
    SimPhone::new(state, quirks)
}

/// The Demo phone, widgets alone, on `quirks`.
pub fn phone(quirks: Quirks) -> SimPhone {
    SimPhone::new(widgets_alone(tidy_sim::fixture::demo()), quirks)
}

pub fn profiles() -> Vec<(&'static str, Quirks)> {
    vec![
        ("ios26_6", Quirks::ios26_6()),
        ("ios27_0", Quirks::ios27_0()),
        ("ios27_2", Quirks::ios27_2()),
        ("ideal", Quirks::ideal()),
    ]
}

/// A session on the phone's state now, with the phone's grid from its metrics.
pub async fn session(p: &SimPhone) -> Session {
    let grid = p.read_grid().await.expect("the sim's metrics parse");
    let reply = p.read_icon_state().await.expect("the sim answers");
    Session::read(&reply, Arc::new(grid), p.looks())
        .expect("the sim's state decodes")
        .0
}

/// Ids of the plain app icons on a page, with the page's position.
pub fn movable(l: &Layout) -> Vec<(usize, ItemId)> {
    let mut out = Vec::new();
    for (i, p) in l.pages().iter().enumerate() {
        for t in p.tiles() {
            if let Tile::Icon(icon) = t
                && matches!(icon.id(), ItemId::Display(_))
                && matches!(icon.kind(), tidy_core::IconKind::App { .. })
            {
                out.push((i, icon.id().clone()));
            }
        }
    }
    out
}

/// Move the `n`-th movable icon to page `to` at `index` (clamped). `false` when the edit fails.
pub fn edit_move(s: &mut Session, n: usize, to: usize, index: usize) -> bool {
    let all = movable(s.layout());
    if all.is_empty() {
        return false;
    }
    let (_, id) = all[n % all.len()].clone();
    let pages = s.layout().pages();
    let page = &pages[to % pages.len()];
    let key = page.key();
    let index = index % (page.tiles().len() + 1);
    s.move_item(
        &id,
        tidy_core::Place {
            container: tidy_core::Container::Page(key),
            index,
        },
    )
    .is_ok()
}

/// Everything an apply needs that is not the phone.
#[derive(Clone, Default)]
pub struct Bench {
    pub store: MemStore,
    pub backups: MemBackups,
}

static NEXT_APPLY: AtomicU64 = AtomicU64::new(1);

pub fn apply_id() -> ApplyId {
    ApplyId::parse(&format!(
        "apply-{}",
        NEXT_APPLY.fetch_add(1, Ordering::Relaxed)
    ))
    .unwrap()
}

pub fn config() -> ApplyConfig {
    ApplyConfig::default()
}

impl Bench {
    pub fn new() -> Self {
        Self::default()
    }

    /// These stores with `backups` in place of the bench's own.
    pub fn stores_with<'a, B>(&'a self, backups: &'a B) -> Stores<'a, B> {
        Stores::new(backups, &self.store)
    }

    pub fn stores(&self) -> Stores<'_, MemBackups> {
        self.stores_with(&self.backups)
    }

    /// Apply the session's draft as approved, with `cfg`, stopping after `stop_after` effects.
    pub async fn run_with(
        &self,
        p: &SimPhone,
        s: &mut Session,
        cfg: ApplyConfig,
        stop_after: Option<usize>,
    ) -> Result<Report, Stopped> {
        let approved = tidy_engine::Approval::of(&p.udid(), s);
        let mut ids = uuids();
        let now = || UNIX_EPOCH + Duration::from_hours(500_000);
        tidy_engine::apply(
            p,
            &self.stores(),
            ApplyRequest {
                id: apply_id(),
                udid: p.udid(),
                session: s,
                approved,
                flags: WireFlags::default(),
                policy: ReadbackPolicy::default(),
                helpers: HelperList::default(),
                config: cfg,
                reply_wait: Duration::from_secs(3),
            },
            Host {
                page_ids: &mut ids,
                now: &now,
                stop_after,
            },
        )
        .await
    }

    pub async fn run(&self, p: &SimPhone, s: &mut Session) -> Report {
        self.run_with(p, s, config(), None)
            .await
            .expect("no stop was asked")
    }

    /// Apply the session's draft as approved under the journal name `id`.
    pub async fn run_id(&self, p: &SimPhone, s: &mut Session, id: ApplyId) -> Report {
        let approved = tidy_engine::Approval::of(&p.udid(), s);
        let mut ids = uuids();
        let now = || UNIX_EPOCH + Duration::from_hours(500_000);
        tidy_engine::apply(
            p,
            &self.stores(),
            ApplyRequest {
                id,
                udid: p.udid(),
                session: s,
                approved,
                flags: WireFlags::default(),
                policy: ReadbackPolicy::default(),
                helpers: HelperList::default(),
                config: config(),
                reply_wait: Duration::from_secs(3),
            },
            Host {
                page_ids: &mut ids,
                now: &now,
                stop_after: None,
            },
        )
        .await
        .expect("no stop was asked")
    }

    /// The Restore a human approved, with `cfg`, stopping after `stop_after` effects.
    pub async fn restore_with(
        &self,
        p: &SimPhone,
        offer: RestoreOffer,
        cfg: ApplyConfig,
        stop_after: Option<usize>,
    ) -> Result<Report, Stopped> {
        let mut ids = uuids();
        let now = || UNIX_EPOCH + Duration::from_hours(500_001);
        tidy_engine::restore(
            p,
            &self.stores(),
            RestoreRequest {
                id: apply_id(),
                offer,
                flags: WireFlags::default(),
                policy: ReadbackPolicy::default(),
                helpers: HelperList::default(),
                config: cfg,
                reply_wait: Duration::from_secs(3),
            },
            Host {
                page_ids: &mut ids,
                now: &now,
                stop_after,
            },
        )
        .await
    }

    pub async fn restore(&self, p: &SimPhone, offer: RestoreOffer) -> Report {
        self.restore_with(p, offer, config(), None)
            .await
            .expect("no stop was asked")
    }

    /// Recovery with the default I/O deadline.
    pub async fn recover(&self, p: &SimPhone) -> Vec<Recovered> {
        tidy_engine::recover(p, &self.stores(), &p.udid(), &config())
            .await
            .expect("recovery runs")
    }
}

/// A store whose process dies after `left` journal lines: every later line fails unwritten.
pub struct Dying<'a> {
    store: &'a MemStore,
    left: AtomicUsize,
}

impl<'a> Dying<'a> {
    pub fn new(store: &'a MemStore, left: usize) -> Self {
        Self {
            store,
            left: AtomicUsize::new(left),
        }
    }

    fn line(&self) -> Result<(), StoreError> {
        self.left
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .map(drop)
            .map_err(|_| StoreError::Io(std::io::ErrorKind::Other))
    }
}

impl Locks for Dying<'_> {
    fn try_lock(&self, u: &Udid) -> Result<Option<WriteLock>, StoreError> {
        self.store.try_lock(u)
    }
}

impl Journals for Dying<'_> {
    fn begin(&self, u: &Udid, a: &ApplyId, r: &Record) -> Result<(), StoreError> {
        self.line()?;
        self.store.begin(u, a, r)
    }

    fn append(&self, u: &Udid, a: &ApplyId, r: &Record) -> Result<(), StoreError> {
        self.line()?;
        self.store.append(u, a, r)
    }

    fn records(&self, u: &Udid, a: &ApplyId) -> Result<Vec<Record>, StoreError> {
        self.store.records(u, a)
    }

    fn applies(&self, u: &Udid) -> Result<Vec<ApplyId>, StoreError> {
        self.store.applies(u)
    }
}

impl PinLedger for Dying<'_> {
    fn load(&self, u: &Udid) -> Result<tidy_core::PinBook, StoreError> {
        self.store.load(u)
    }

    fn save(&self, book: &tidy_core::PinBook) -> Result<(), StoreError> {
        self.store.save(book)
    }
}

/// A page id source: counts up, uppercase, fake.
pub fn uuids() -> impl FnMut() -> PageUuid + Send {
    let mut n = 0u64;
    move || {
        n += 1;
        PageUuid::parse(&format!("0000AAAA-0000-4000-8000-{n:012X}")).expect("a valid UUID")
    }
}

/// The time backups are named by in the tests.
pub fn now() -> SystemTime {
    UNIX_EPOCH
}

/// The Demo phone exactly as the app's Demo mode runs it: `tidy_sim::fixture::demo_device`'s
/// state and profile, behind the engine's ports.
pub fn demo_phone() -> SimPhone {
    let d = tidy_sim::fixture::demo_device();
    SimPhone::new(d.state().clone(), d.quirks().clone())
}
