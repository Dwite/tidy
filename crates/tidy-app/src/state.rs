//! The editor's state, and every way the person changes it.
//!
//! A handler here does arithmetic and pure edits only. A device call goes through the engine
//! thread ([`crate::engine`]) and comes back as an [`Event`] that `poll` applies.

use std::sync::Arc;

use rune::{Drag, Live, Phase, Tx};
use tidy_core::{
    DockTile, Folder, FolderKey, Inventory, ItemId, Layout, PageKey, Session, Source, Tile,
    WireFlags, WriteContext, validate,
};
use tidy_engine::RestoreOffer;

use crate::aim::{self, Aim, Frame, Refusal, Scene, Spot, Target};
use crate::art::IconCache;
use crate::changes::{self, ChangeLine};
use crate::demo::{DEMO_NAME, DemoPhone};
use crate::engine::{
    AppNames, Applied, ApplyJob, Backend, Checked, EngineHandle, Event, LoadError, Refreshed,
    RestoreJob, Restored, Stage, demo_config, load_blocking,
};
use crate::geo::{self, Rect};
use crate::labels::{each_item, icon_label, item_key};
use crate::sheet::{
    Finish, Job, Review, Sheet, Verdict, Work, finish_checked, finish_from, needs_check,
    warning_text,
};

/// Pointer travel before a press becomes a lift.
const LIFT_DISTANCE: f32 = 4.0;
/// How long the pointer rests on an icon before the drop makes a folder.
pub const MERGE_DWELL: f64 = 0.45;
/// How long the pointer rests at a screen edge before the page turns.
pub const EDGE_DWELL: f64 = 0.7;
/// How long a notice shows.
const NOTICE_SECONDS: f64 = 3.2;

/// Where a held icon rests, so a wait can end in an action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Zone {
    /// Over an icon the held one could merge with.
    Tile(ItemId),
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hover {
    pub zone: Option<Zone>,
    pub since: f64,
    pub armed: bool,
}

/// An icon the pointer holds.
pub struct Carry {
    pub item: ItemId,
    /// The tile box at the press, in screen points. The held tile stays laid out here, and a live
    /// offset moves it with the pointer.
    pub origin: Rect,
    grab: [f32; 2],
    pub pointer: [f32; 2],
    pub lifted: bool,
    pub target: Option<Target>,
    pub preview: Option<Layout>,
    pub refusal: Option<Refusal>,
    pub hover: Hover,
    /// The scene and the spot of the last aim: the aim runs again only on a new spot.
    aimed: Option<(Frame, Spot)>,
}

/// A short message under the phone: why a drop was refused.
pub struct Notice {
    pub text: &'static str,
    due: f64,
}

/// A Restore the person may still approve, with the outcome it was offered with. The editor keeps
/// it until a read shows the phone holds something else than the state the person saw.
struct Attention {
    offer: RestoreOffer,
    finish: Finish,
}

/// The editor.
pub struct Tidy {
    backend: Backend,
    engine: EngineHandle,
    readbacks: u8,
    /// `None` while the engine holds it for an apply, a Restore or a refresh.
    session: Option<Session>,
    names: AppNames,
    /// The phone's apps from the first read, for the check of the draft at review.
    inventory: Option<Inventory>,
    base: Layout,
    draft: Layout,
    lines: Vec<ChangeLine>,
    art: IconCache,
    page: usize,
    open_folder: Option<FolderKey>,
    carry: Option<Carry>,
    /// Travel of the held icon, drawn by the frame without running the view (O§12).
    offset: Live<[f32; 2]>,
    sheet: Sheet,
    /// The sheet opened on its present body: no other body showed before it.
    sheet_fresh: bool,
    attention: Option<Attention>,
    /// A write may have landed unseen, or an earlier one is open: no review until Check Phone.
    unchecked: bool,
    /// The base and the draft of the write in flight, for the sheet's differences.
    applying: Option<(Layout, Layout)>,
    /// The outcome of a Restore, waiting for the phone to be read again.
    restored: Option<Finish>,
    notice: Option<Notice>,
    load_error: Option<LoadError>,
    clock: f64,
    /// Times a drag ran the aim and its preview.
    aims: u64,
    /// The window is the key window: the sidebar draws its selection in the accent.
    window_active: bool,
}

impl Default for Tidy {
    fn default() -> Self {
        Self::demo()
    }
}

impl Tidy {
    /// The app on the Demo phone, with the apply paced for a person to watch.
    #[must_use]
    pub fn demo() -> Self {
        Self::on(Backend::Demo(Arc::new(DemoPhone::new())), &demo_config())
    }

    /// The app on `backend`. The phone is read before the first frame: for Demo it is in memory.
    #[must_use]
    pub fn on(backend: Backend, config: &tidy_core::ApplyConfig) -> Self {
        let loaded = load_blocking(&backend);
        let engine = EngineHandle::spawn(backend.clone(), *config);
        let mut tidy = Self {
            backend,
            engine,
            readbacks: config.readbacks.max(1),
            session: None,
            names: AppNames::new(),
            inventory: None,
            base: empty_layout(),
            draft: empty_layout(),
            lines: Vec::new(),
            art: IconCache::default(),
            page: 0,
            open_folder: None,
            carry: None,
            offset: Live::new([0.0, 0.0]),
            sheet: Sheet::Closed,
            sheet_fresh: false,
            attention: None,
            unchecked: false,
            applying: None,
            restored: None,
            notice: None,
            load_error: None,
            clock: 0.0,
            aims: 0,
            window_active: true,
        };
        match loaded {
            Ok(loaded) => {
                tidy.names = loaded.names;
                tidy.inventory = loaded.inventory;
                tidy.session = Some(loaded.session);
                tidy.sync();
            }
            Err(e) => tidy.load_error = Some(e),
        }
        tidy
    }

    /// The window's waker, so the engine can wake `poll`.
    pub fn set_waker(&self, waker: rune::Waker) {
        self.engine.set_waker(waker);
    }

    // ---- reading ---------------------------------------------------------------------------

    /// The device picker's one entry today.
    #[must_use]
    pub fn device_name(&self) -> &'static str {
        match self.backend {
            Backend::Demo(_) => DEMO_NAME,
        }
    }

    /// The layout the phone showed at the last read.
    #[must_use]
    pub fn base(&self) -> &Layout {
        &self.base
    }

    /// The layout the person is building.
    #[must_use]
    pub fn draft(&self) -> &Layout {
        &self.draft
    }

    /// The layout to draw: the draft, with the held icon moved to where it would land.
    #[must_use]
    pub fn shown(&self) -> &Layout {
        self.carry
            .as_ref()
            .and_then(|c| c.preview.as_ref())
            .unwrap_or(&self.draft)
    }

    #[must_use]
    pub fn lines(&self) -> &[ChangeLine] {
        &self.lines
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.session.as_ref().is_some_and(Session::can_undo)
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.session.as_ref().is_some_and(Session::can_redo)
    }

    #[must_use]
    pub fn page(&self) -> usize {
        self.page
    }

    #[must_use]
    pub fn page_count(&self) -> usize {
        self.draft.pages().len()
    }

    #[must_use]
    pub fn open_folder(&self) -> Option<FolderKey> {
        self.open_folder
    }

    #[must_use]
    pub fn carry(&self) -> Option<&Carry> {
        self.carry.as_ref().filter(|c| c.lifted)
    }

    #[must_use]
    pub fn sheet(&self) -> &Sheet {
        &self.sheet
    }

    /// Whether the sheet opened on what it shows now, rather than moving to it from another
    /// state: a body that replaces another waits for the old one to fade out.
    #[must_use]
    pub fn sheet_fresh(&self) -> bool {
        self.sheet_fresh
    }

    fn show(&mut self, sheet: Sheet) {
        self.sheet_fresh = matches!(self.sheet, Sheet::Closed);
        self.sheet = sheet;
    }

    #[must_use]
    pub fn window_active(&self) -> bool {
        self.window_active
    }

    pub fn set_window_active(&mut self, active: bool) {
        self.window_active = active;
    }

    /// Whether tidy must read the phone (Check Phone) before the next review.
    #[must_use]
    pub fn needs_check(&self) -> bool {
        self.unchecked
    }

    /// Whether a Restore offer waits for the person.
    #[must_use]
    pub fn can_restore(&self) -> bool {
        self.attention.is_some()
    }

    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_ref().map(|n| n.text)
    }

    #[must_use]
    pub fn load_error(&self) -> Option<LoadError> {
        self.load_error
    }

    #[must_use]
    pub fn readbacks(&self) -> u8 {
        self.readbacks
    }

    #[must_use]
    pub fn names(&self) -> &AppNames {
        &self.names
    }

    /// Times a drag ran the aim and its preview: once per cell the pointer enters, not per frame
    /// (O§12).
    #[must_use]
    pub fn aims(&self) -> u64 {
        self.aims
    }

    /// The live offset of the held tile.
    #[must_use]
    pub fn offset(&self) -> &Live<[f32; 2]> {
        &self.offset
    }

    /// The art of an item, made on first use.
    pub fn art(&mut self, id: &ItemId, label: &str) -> crate::art::IconArt {
        self.art.get(id, &item_key(id), label).clone()
    }

    /// The art of an item already shown.
    #[must_use]
    pub fn art_of(&self, id: &ItemId) -> Option<&crate::art::IconArt> {
        self.art.peek(id)
    }

    /// Whether the page of `key` differs from the phone's: for the sidebar's dot.
    #[must_use]
    pub fn page_changed(&self, key: PageKey) -> bool {
        let Some(page) = self.draft.pages().iter().find(|p| p.key() == key) else {
            return false;
        };
        match self.base.pages().iter().find(|p| p.key() == key) {
            Some(before) => !Arc::ptr_eq(before, page) && **before != **page,
            None => true,
        }
    }

    /// The folder `key` in the draft.
    #[must_use]
    pub fn folder(&self, key: FolderKey) -> Option<&Folder> {
        find_folder(&self.draft, key)
    }

    /// The folder `key` in what is shown.
    #[must_use]
    pub fn shown_folder(&self, key: FolderKey) -> Option<&Folder> {
        find_folder(self.shown(), key)
    }

    // ---- state kept in step with the session -----------------------------------------------

    /// Take the session's layouts and rebuild what depends on them. Run after every edit.
    pub fn sync(&mut self) {
        let Some(session) = &self.session else { return };
        self.draft = session.layout().clone();
        self.base = session.base().clone();
        self.lines = changes::lines(&self.base, &self.draft, &self.names);
        let art = &mut self.art;
        each_item(&self.draft, &self.names, |id, label| {
            art.get(&id, &item_key(&id), &label);
        });
        let pages = self.draft.pages().len();
        self.page = self.page.min(pages.saturating_sub(1));
        if self
            .open_folder
            .is_some_and(|k| find_folder(&self.draft, k).is_none())
        {
            self.open_folder = None;
        }
    }

    // ---- edits -----------------------------------------------------------------------------

    pub fn undo(&mut self) {
        if self.carry.is_some() || !matches!(self.sheet, Sheet::Closed) {
            return;
        }
        if self.session.as_mut().is_some_and(Session::undo) {
            self.sync();
        }
    }

    pub fn redo(&mut self) {
        if self.carry.is_some() || !matches!(self.sheet, Sheet::Closed) {
            return;
        }
        if self.session.as_mut().is_some_and(Session::redo) {
            self.sync();
        }
    }

    /// Take every edit back, one undo step each: they stay on the redo stack.
    pub fn revert_all(&mut self) {
        if self.carry.is_some() || !matches!(self.sheet, Sheet::Closed) {
            return;
        }
        if let Some(session) = self.session.as_mut() {
            while session.undo() {}
        }
        self.sync();
    }

    pub fn set_page(&mut self, page: usize) {
        let last = self.page_count().saturating_sub(1);
        let page = page.min(last);
        if page != self.page {
            self.page = page;
            self.open_folder = None;
        }
    }

    pub fn open_folder_at(&mut self, key: FolderKey) {
        if find_folder(&self.draft, key).is_some() {
            self.open_folder = Some(key);
        }
    }

    pub fn close_folder(&mut self) {
        self.open_folder = None;
    }

    // ---- drag ------------------------------------------------------------------------------

    /// One phase of a drag that started on the tile of `item`, laid out at `origin`.
    pub fn drag(&mut self, item: &ItemId, origin: Rect, d: &Drag, tx: &mut Tx) {
        self.clock = tx.clock();
        if self.session.is_none() || !matches!(self.sheet, Sheet::Closed) {
            return;
        }
        match d.phase {
            Phase::Down => {
                self.carry = Some(Carry {
                    item: item.clone(),
                    origin,
                    grab: [d.start_x, d.start_y],
                    pointer: [origin.x + d.start_x, origin.y + d.start_y],
                    lifted: false,
                    target: None,
                    preview: None,
                    refusal: None,
                    hover: Hover {
                        zone: None,
                        since: 0.0,
                        armed: false,
                    },
                    aimed: None,
                });
            }
            Phase::Move => self.carry_to([d.dx, d.dy], tx),
            Phase::Up if d.cancelled() => {
                self.carry = None;
                self.offset.set([0.0, 0.0]);
            }
            Phase::Up => self.drop_held(item, tx),
        }
    }

    fn carry_to(&mut self, travel: [f32; 2], tx: &mut Tx) {
        let Some(c) = self.carry.as_mut() else { return };
        c.pointer = [
            c.origin.x + c.grab[0] + travel[0],
            c.origin.y + c.grab[1] + travel[1],
        ];
        if !c.lifted {
            if travel[0].hypot(travel[1]) < LIFT_DISTANCE {
                tx.live_only();
                return;
            }
            c.lifted = true;
        }
        self.offset.set(travel);
        if self.retarget(tx, false) {
            tx.animated();
        } else {
            tx.live_only();
        }
    }

    /// Aim the held icon at the pointer again. `true` when the target or the refusal changed.
    /// Inside the spot of the last aim it does nothing, unless `fresh`: the page turned or a
    /// wait armed a merge.
    fn retarget(&mut self, tx: &mut Tx, fresh: bool) -> bool {
        let clock = tx.clock();
        let Self {
            carry,
            draft,
            page,
            open_folder,
            aims,
            ..
        } = self;
        let Some(c) = carry.as_mut() else {
            return false;
        };
        let scene = Scene {
            layout: draft,
            page: *page,
            open_folder: *open_folder,
        };
        let frame = match c.aimed {
            Some((frame, _)) if !fresh => frame,
            _ => Frame::of(&scene, &c.item),
        };
        let spot = aim::spot(&frame, c.pointer);
        if !fresh && c.aimed.is_some_and(|(_, last)| last == spot) {
            return false;
        }
        c.aimed = Some((frame, spot));
        let zone = zone_at(&scene, &c.item, c.pointer, *page, draft.pages().len());
        if zone != c.hover.zone {
            c.hover = Hover {
                zone,
                since: clock,
                armed: false,
            };
            if c.hover.zone.is_some() {
                let wait = if matches!(c.hover.zone, Some(Zone::Tile(_))) {
                    MERGE_DWELL
                } else {
                    EDGE_DWELL
                };
                tx.wake_at(clock + wait);
            }
        }
        let armed = match &c.hover {
            Hover {
                zone: Some(Zone::Tile(id)),
                armed: true,
                ..
            } => Some(id.clone()),
            _ => None,
        };
        let Aim {
            target,
            preview,
            refusal,
        } = aim::aim(&scene, &c.item, c.pointer, armed.as_ref());
        *aims += 1;
        let changed = target != c.target || refusal != c.refusal;
        c.target = target;
        c.preview = preview;
        c.refusal = refusal;
        changed
    }

    fn drop_held(&mut self, item: &ItemId, tx: &Tx) {
        let Some(c) = self.carry.take() else { return };
        self.offset.set([0.0, 0.0]);
        if !c.lifted {
            if let Some(Tile::Folder(f)) = self
                .draft
                .pages()
                .iter()
                .flat_map(|p| p.tiles())
                .find(|t| &t.id() == item)
            {
                self.open_folder = if self.open_folder == Some(f.key()) {
                    None
                } else {
                    Some(f.key())
                };
            }
            return;
        }
        let outcome = match (&c.target, self.session.as_mut()) {
            (Some(target), Some(session)) => aim::commit(session, &c.item, target),
            (None, _) => Err(c.refusal.unwrap_or(Refusal::Other)),
            (_, None) => Ok(()),
        };
        self.sync();
        if let Err(refusal) = outcome {
            self.say(refusal.text(), tx.clock());
        }
    }

    fn say(&mut self, text: &'static str, now: f64) {
        self.notice = Some(Notice {
            text,
            due: now + NOTICE_SECONDS,
        });
    }

    // ---- the approval sheet ----------------------------------------------------------------

    /// Open the sheet on the change list, with what a check of the draft finds.
    pub fn review(&mut self) {
        if self.carry.is_some()
            || self.unchecked
            || self.lines.is_empty()
            || !matches!(self.sheet, Sheet::Closed)
        {
            return;
        }
        let Some(session) = &self.session else { return };
        let review = self.check(session);
        self.show(Sheet::Review(review));
    }

    /// Validate the draft as the engine will before the send (O§4), with the inventory of the
    /// first read. The engine checks again with a fresh one.
    fn check(&self, session: &Session) -> Review {
        let Some(inventory) = &self.inventory else {
            return Review {
                warnings: vec![
                    "tidy could not read the list of apps, so it checks the layout when you apply."
                        .to_owned(),
                ],
                problems: Vec::new(),
            };
        };
        let draft = session.layout();
        let cx = WriteContext {
            source: Source::of(self.backend.udid(), session),
            inventory,
            grid: draft.grid(),
            flags: &WireFlags::default(),
        };
        match validate(draft, &cx) {
            Ok(v) => Review {
                warnings: v.warnings().iter().map(warning_text).collect(),
                problems: Vec::new(),
            },
            Err(rejection) => Review {
                warnings: Vec::new(),
                problems: rejection
                    .violations()
                    .iter()
                    .map(|v| v.reveal().to_string())
                    .collect(),
            },
        }
    }

    /// Cancel, or close an ended sheet. A write in flight cannot be cancelled here. A Restore
    /// offer outlives the sheet: the toolbar reaches it again.
    pub fn close_sheet(&mut self) {
        if matches!(self.sheet, Sheet::Review(_) | Sheet::Done(_)) {
            self.sheet = Sheet::Closed;
        }
    }

    /// Open the sheet on the Restore offer again.
    pub fn show_restore(&mut self) {
        if self.carry.is_some() || !matches!(self.sheet, Sheet::Closed) {
            return;
        }
        if let Some(a) = &self.attention {
            let finish = a.finish.clone();
            self.show(Sheet::Done(finish));
        }
    }

    /// The Apply button: send the draft the person approved, through the engine.
    pub fn apply(&mut self) {
        if !matches!(&self.sheet, Sheet::Review(r) if r.problems.is_empty()) {
            return;
        }
        let Some(session) = self.session.take() else {
            return;
        };
        let approved = session.layout().clone();
        self.applying = Some((session.base().clone(), approved.clone()));
        self.engine.apply(ApplyJob { session, approved });
        self.show(Sheet::Working(Work {
            job: Job::Apply,
            stage: Stage::Checking,
        }));
    }

    /// Check Phone: close a write left open by reading the phone, then read it again. It never
    /// writes.
    pub fn check_phone(&mut self) {
        if self.carry.is_some() || !matches!(self.sheet, Sheet::Closed | Sheet::Done(_)) {
            return;
        }
        let Some(session) = self.session.take() else {
            return;
        };
        self.engine.check(session);
        self.show(Sheet::Working(Work {
            job: Job::Check,
            stage: Stage::Checking,
        }));
    }

    /// The Restore button. It only runs from the ended sheet that shows the offer, so tidy never
    /// restores by itself.
    pub fn restore(&mut self) {
        if !matches!(&self.sheet, Sheet::Done(f) if f.verdict == Verdict::NeedsAttention) {
            return;
        }
        let Some(Attention { offer, .. }) = self.attention.take() else {
            return;
        };
        self.engine.restore(RestoreJob { offer });
        self.show(Sheet::Working(Work {
            job: Job::Restore,
            stage: Stage::Checking,
        }));
    }

    // ---- poll ------------------------------------------------------------------------------

    /// Apply what the engine sent and what the clock owes. `true` when the view must run.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        self.clock = now;
        let mut dirty = false;
        while let Some(event) = self.engine.try_event() {
            dirty |= self.on_event(event);
        }
        dirty |= self.dwell(now, tx);
        if self.notice.as_ref().is_some_and(|n| now >= n.due) {
            self.notice = None;
            dirty = true;
        }
        dirty
    }

    fn dwell(&mut self, now: f64, tx: &mut Tx) -> bool {
        let Some(c) = self.carry.as_mut() else {
            return false;
        };
        let Some(zone) = c.hover.zone.clone() else {
            return false;
        };
        let wait = if matches!(zone, Zone::Tile(_)) {
            MERGE_DWELL
        } else {
            EDGE_DWELL
        };
        if c.hover.armed || now < c.hover.since + wait {
            return false;
        }
        match zone {
            Zone::Tile(_) => {
                c.hover.armed = true;
            }
            Zone::Left | Zone::Right => {
                c.hover = Hover {
                    zone: Some(zone.clone()),
                    since: now,
                    armed: false,
                };
                tx.wake_at(now + EDGE_DWELL);
                let next = if zone == Zone::Left {
                    self.page.saturating_sub(1)
                } else {
                    self.page + 1
                };
                self.set_page(next);
            }
        }
        self.retarget(tx, true);
        true
    }

    fn on_event(&mut self, event: Event) -> bool {
        match event {
            Event::Stage(stage) => {
                if let Sheet::Working(work) = &mut self.sheet {
                    work.stage = stage;
                }
                true
            }
            Event::Applied(done) => {
                let Applied {
                    session,
                    mut report,
                    backup_at,
                } = *done;
                self.session = Some(session);
                self.forget_moot_offer();
                self.unchecked |= needs_check(&report.outcome);
                let mut finish = finish_from(&report, backup_at.map(time_text));
                if let (Some((base, approved)), Some(s)) = (self.applying.take(), &self.session) {
                    if finish.verdict == Verdict::NeedsAttention {
                        finish.differences = changes::lines(s.base(), &approved, &self.names)
                            .into_iter()
                            .map(|l| l.text)
                            .collect();
                    }
                    finish.lost = changes::lost(&base, &approved, &self.names, report.conflicts());
                }
                self.offered(report.take_restore_offer(), &finish);
                self.show(Sheet::Done(finish));
                self.sync();
                true
            }
            Event::Restored(done) => {
                let Restored {
                    mut report,
                    backup_at,
                } = *done;
                self.unchecked |= needs_check(&report.outcome);
                let finish = finish_from(&report, backup_at.map(time_text));
                self.offered(report.take_restore_offer(), &finish);
                self.restored = Some(finish);
                if let Some(session) = self.session.take() {
                    self.engine.refresh(session);
                }
                true
            }
            Event::Refreshed(done) => {
                let Refreshed { session, loaded } = *done;
                self.session = Some(session);
                self.sync();
                if loaded.is_ok() {
                    self.forget_moot_offer();
                }
                let mut finish = self.restored.take();
                if let (Err(_), Some(f)) = (loaded, finish.as_mut()) {
                    f.notes
                        .push("tidy could not read the phone again after the restore.".to_owned());
                }
                if let Some(f) = finish {
                    self.show(Sheet::Done(f));
                }
                true
            }
            Event::Checked(done) => {
                self.checked(*done);
                true
            }
        }
    }
}

impl Tidy {
    fn checked(&mut self, done: Checked) {
        let Checked {
            session,
            recovered,
            loaded,
        } = done;
        self.session = Some(session);
        // `None`: recovery could not run, so a write may still be open.
        let open = recovered
            .as_ref()
            .is_none_or(|all| all.iter().any(|r| !r.closed));
        let mut recovered = recovered.unwrap_or_default();
        let outcome = recovered.last().map(|r| r.outcome.clone());
        let offer = recovered.iter_mut().find_map(|r| r.offer.take());
        let mut finish = finish_checked(outcome.as_ref(), open);
        match &loaded {
            // `base` and `draft` still hold the layouts from before the check.
            Ok(conflicts) => {
                finish.lost = changes::lost(&self.base, &self.draft, &self.names, conflicts);
                self.forget_moot_offer();
            }
            Err(_) => finish
                .notes
                .push("tidy could not read the Home Screen after the check.".to_owned()),
        }
        self.unchecked = open || loaded.is_err();
        self.offered(offer, &finish);
        self.show(Sheet::Done(finish));
        self.sync();
    }

    fn offered(&mut self, offer: Option<RestoreOffer>, finish: &Finish) {
        if let Some(offer) = offer {
            self.attention = Some(Attention {
                offer,
                finish: finish.clone(),
            });
        }
    }

    /// Drop the Restore offer once the session's last read of the phone is not the state the
    /// person was shown: a Restore would refuse it (`Drift`), so the offer is moot.
    fn forget_moot_offer(&mut self) {
        let (Some(a), Some(session)) = (&self.attention, &self.session) else {
            return;
        };
        if session.base_reply().content_digest() != a.offer.seen() {
            self.attention = None;
        }
    }
}

/// `2:41 PM`, on the Mac's clock.
fn time_text(at: std::time::SystemTime) -> String {
    let ms = at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let t = rune::LocalTime::at(ms);
    let hour = match t.hour % 12 {
        0 => 12,
        h => h,
    };
    let half = if t.hour < 12 { "AM" } else { "PM" };
    format!("{hour}:{:02} {half}", t.minute)
}

fn empty_layout() -> Layout {
    Layout::new(
        Arc::new(tidy_core::Grid::default()),
        Arc::new(Vec::new()),
        Vec::new(),
    )
    .expect("an empty layout is valid")
}

fn find_folder(layout: &Layout, key: FolderKey) -> Option<&Folder> {
    layout
        .dock()
        .iter()
        .filter_map(|t| match t {
            DockTile::Folder(f) => Some(f),
            DockTile::Icon(_) => None,
        })
        .chain(layout.pages().iter().flat_map(|p| {
            p.tiles().iter().filter_map(|t| match t {
                Tile::Folder(f) => Some(f),
                _ => None,
            })
        }))
        .find(|f| f.key() == key)
}

fn zone_at(scene: &Scene, item: &ItemId, p: [f32; 2], page: usize, pages: usize) -> Option<Zone> {
    if let Some(onto) = aim::merge_candidate(scene, item, p) {
        return Some(Zone::Tile(onto));
    }
    let on_screen = (0.0..geo::DOCK_Y).contains(&p[1]);
    if on_screen && p[0] < geo::EDGE && page > 0 {
        return Some(Zone::Left);
    }
    (on_screen && p[0] > geo::SCREEN_W - geo::EDGE && page + 1 < pages).then_some(Zone::Right)
}

/// The label an icon shows, for tests and the sidebar.
#[must_use]
pub fn label_of(tidy: &Tidy, icon: &tidy_core::Icon) -> String {
    icon_label(&tidy.names, icon)
}

impl Tidy {
    /// Run `edit` on the session as one step of the person's work, then take its layouts.
    /// Scenes and tests use it for edits the pointer would make.
    pub fn edit(&mut self, edit: impl FnOnce(&mut Session)) {
        if let Some(session) = self.session.as_mut() {
            edit(session);
        }
        self.sync();
    }
}
