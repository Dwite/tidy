//! The editor's state, and every way the person changes it.
//!
//! A handler here does arithmetic and pure edits only. A device call goes through the engine
//! thread ([`crate::engine`]) and comes back as an [`Event`] that `poll` applies.

use std::sync::Arc;

use rune::{Drag, Live, Phase, Tx};
use tidy_core::{
    ContentDigest, DockTile, Folder, FolderKey, Inventory, ItemId, Layout, Outcome, PageKey,
    PhoneRead, Session, Source, Tile, WireFlags, WriteContext, validate,
};
use tidy_engine::{Approval, MemStore, RestoreOffer};

mod chat_flow;

use crate::aim::{self, Aim, Frame, Refusal, Scene, Spot, Target};
use crate::art::IconCache;
use crate::changes::{self, ChangeLine};
use crate::chat::Assistant;
use crate::demo::{DEMO_NAME, DemoPhone};
use crate::engine::{
    AppNames, Applied, ApplyJob, Backend, Checked, EngineHandle, Event, KeepError, LoadError, Pace,
    Reconciled, Refreshed, RestoreJob, Restored, Stage, demo_config, load_blocking,
};
use crate::geo::{self, Rect};
use crate::labels::{each_item, icon_label, item_key};
use crate::marks::{Canvas, Marks};
use crate::sheet::{
    Finish, Job, Latest, Review, Sheet, Verdict, Work, finish_checked, finish_for, finish_from,
    finish_moved_offer, folded_note, needs_check, problem, unchecked, warning_text,
    web_clips_added, with_latest, with_web_clips,
};

/// Pointer travel before a press becomes a lift.
const LIFT_DISTANCE: f32 = 4.0;
/// How long the pointer rests on an icon before the drop makes a folder.
pub const MERGE_DWELL: f64 = 0.45;
/// How long the pointer rests at a screen edge before the page turns.
pub const EDGE_DWELL: f64 = 0.7;
/// How long a notice shows.
const NOTICE_SECONDS: f64 = 3.2;
/// How long a sheet body waits for the body it replaces to fade out (`view::approval`).
pub const SHEET_WAIT: f32 = 0.12;
/// How long a sheet body takes to fade in.
pub const SHEET_FADE_IN: f32 = 0.14;
/// Time after a sheet's body has faded in, at its slowest, before Apply or Restore takes a
/// click or Return: as macOS ignores a click on a sheet that just appeared.
const SEND_GUARD: f64 = 0.1;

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

/// A Restore offer the journals hold open: the person decides, Restore or Keep. The journals
/// are its only source (an apply's report, a Restore's report, a recovery), so the editor never
/// holds an offer they closed.
struct Attention {
    offer: RestoreOffer,
    /// The words of the outcome that made the offer.
    finish: Finish,
}

/// A Restore that ended, waiting for the editor to read the phone again: only that read says
/// whether the phone still shows what the Restore left.
struct AfterRestore {
    finish: Finish,
    outcome: Outcome,
    /// The newest read the Restore judged: the state its outcome stands for.
    last_read: Option<PhoneRead>,
}

/// How many layouts writes were planned on the editor keeps, for the moves of a later offer.
const SENT_KEPT: usize = 8;

/// The editor.
pub struct Tidy {
    backend: Backend,
    engine: EngineHandle,
    /// The journals, lock and pin book the engine thread uses: the chat reads its backups.
    store: MemStore,
    /// The chat with a model, once [`Tidy::enable_chat`] gave the window one.
    assistant: Option<Assistant>,
    /// Where a handler writes when no assistant exists (it never shows).
    chat_spare: rune::TextEdit,
    waker: Option<rune::Waker>,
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
    /// The words of the sheet's "More below" cue: empty, so neither drawn nor spoken, unless its
    /// middle hides content under the bottom edge. Set by the scroll, without running the view.
    more_below: rune::LiveText,
    sheet: Sheet,
    /// The sheet opened on its present body: no other body showed before it.
    sheet_fresh: bool,
    /// Counts the bodies the sheet showed: a report that a body's buttons came on screen is for
    /// the body it names.
    sheet_shown: u64,
    /// When a frame first drew the present body's buttons and what a send also does on screen.
    /// Apply and Restore take a press only [`SEND_GUARD`] after the body faded in from then.
    presented: Option<f64>,
    attention: Option<Attention>,
    /// A write may have landed unseen, or an earlier one is open: no review until Check Phone.
    unchecked: bool,
    /// The base and the draft of the write in flight, for the sheet's differences.
    applying: Option<(Layout, Layout)>,
    /// The layouts this run's writes were planned on, by the content of the read each was
    /// planned on, newest last: a write's backup holds that content, so a Restore offer lists
    /// the moves back to it.
    sent: Vec<(ContentDigest, Layout)>,
    /// The words of the offer a Restore in flight spends, in case it does not land.
    restoring: Option<Finish>,
    /// The outcome of a Restore, waiting for the phone to be read again.
    restored: Option<AfterRestore>,
    /// Lists of the sheet the person expanded past their first lines.
    expanded: Vec<&'static str>,
    notice: Option<Notice>,
    load_error: Option<LoadError>,
    clock: f64,
    /// Times a drag ran the aim and its preview.
    aims: u64,
    /// The window is the key window: the sidebar draws its selection in the accent.
    window_active: bool,
    /// The marks the person and the assistant draw on the canvas: notes beside the layout (O§10).
    marks: Marks,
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
        Self::on(
            Backend::Demo(Arc::new(DemoPhone::new())),
            &demo_config(),
            Pace::real(),
        )
    }

    /// The app on `backend`, its engine clock at `pace`. The phone is read before the first
    /// frame: for Demo it is in memory. The engine then recovers ([`Event::Recovered`]): the
    /// Restore offers the journals hold come back before any write.
    #[must_use]
    pub fn on(backend: Backend, config: &tidy_core::ApplyConfig, pace: Pace) -> Self {
        Self::with_store(backend, MemStore::default(), config, pace)
    }

    /// As [`Tidy::on`], with the journals, the write lock and the pin book in `store`. The Demo
    /// keeps them in memory, so a restart forgets them (see [`EngineHandle::spawn`]).
    #[must_use]
    pub fn with_store(
        backend: Backend,
        store: MemStore,
        config: &tidy_core::ApplyConfig,
        pace: Pace,
    ) -> Self {
        let loaded = load_blocking(&backend);
        let engine = EngineHandle::spawn(backend.clone(), store.clone(), *config, pace);
        let mut tidy = Self {
            backend,
            engine,
            store,
            assistant: None,
            chat_spare: rune::TextEdit::new(""),
            waker: None,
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
            more_below: rune::LiveText::new(""),
            sheet: Sheet::Closed,
            sheet_fresh: false,
            sheet_shown: 0,
            presented: None,
            attention: None,
            unchecked: false,
            applying: None,
            sent: Vec::new(),
            restoring: None,
            restored: None,
            expanded: Vec::new(),
            notice: None,
            load_error: None,
            clock: 0.0,
            aims: 0,
            window_active: true,
            marks: Marks::default(),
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
    pub fn set_waker(&mut self, waker: rune::Waker) {
        self.engine.set_waker(waker.clone());
        if let Some(a) = &self.assistant {
            a.link().set_waker(waker.clone());
        }
        self.waker = Some(waker);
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
        // A body of the same kind stays on screen with new words: a press waits again from now.
        // Any other comes on screen first.
        let same = std::mem::discriminant(&self.sheet) == std::mem::discriminant(&sheet);
        self.presented = self.presented.filter(|_| same).map(|_| self.clock);
        self.sheet_shown += 1;
        self.sheet = sheet;
        self.expanded.clear();
        // A new body reports its own scroll; until it does, no cue from the old one shows.
        self.more_below.set("");
    }

    /// Which body the sheet shows: [`Tidy::buttons_on_screen`] takes it back.
    #[must_use]
    pub fn sheet_shown(&self) -> u64 {
        self.sheet_shown
    }

    /// A frame drew the buttons of body `shown` on screen (`on`), or they left it. Only a
    /// report for the present body counts.
    pub fn buttons_on_screen(&mut self, shown: u64, on: bool) {
        if shown != self.sheet_shown {
            return;
        }
        self.presented = if on {
            self.presented.or(Some(self.clock))
        } else {
            None
        };
    }

    /// Whether Apply or Restore takes a press now: a frame drew the sheet's buttons and what the
    /// send also does on screen, and the body has faded in since.
    #[must_use]
    pub fn send_armed(&self) -> bool {
        let wait = f64::from(SHEET_WAIT + SHEET_FADE_IN) + SEND_GUARD;
        self.presented.is_some_and(|at| self.clock >= at + wait)
    }

    /// Whether the person opened the whole of the sheet's list `key`.
    #[must_use]
    pub fn expanded(&self, key: &str) -> bool {
        self.expanded.contains(&key)
    }

    /// Show every line of the sheet's list `key`.
    pub fn expand(&mut self, key: &'static str) {
        if !self.expanded.contains(&key) {
            self.expanded.push(key);
        }
    }

    #[must_use]
    pub fn window_active(&self) -> bool {
        self.window_active
    }

    pub fn set_window_active(&mut self, active: bool) {
        self.window_active = active;
    }

    /// What the editor's latest read of the phone showed, content and grid: the state an
    /// approval made now is planned on. `None` while the engine holds the session.
    #[must_use]
    pub fn observed(&self) -> Option<PhoneRead> {
        self.session.as_ref().map(Session::observed)
    }

    /// Whether tidy must read the phone (Check Phone) before the next review.
    #[must_use]
    pub fn needs_check(&self) -> bool {
        self.unchecked
    }

    /// Whether a Restore offer waits for the person to decide, Restore or Keep. No review of a
    /// new write until they do.
    #[must_use]
    pub fn can_restore(&self) -> bool {
        self.attention.is_some()
    }

    /// Whether a new write may be reviewed: no write is open and no offer waits for a decision.
    #[must_use]
    pub fn can_review(&self) -> bool {
        !self.unchecked && self.attention.is_none()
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

    /// The words of the sheet's "More below" cue (see `view::approval`).
    #[must_use]
    pub fn more_below(&self) -> &rune::LiveText {
        &self.more_below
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

    /// The marks on the canvas.
    #[must_use]
    pub fn marks(&self) -> &Marks {
        &self.marks
    }

    /// Run `f` on the marks with the screen's scene. The scene borrows the layouts, so the marks
    /// cannot reach the session: a mark is never an edit.
    pub(crate) fn with_marks<R>(&mut self, f: impl FnOnce(&mut Marks, &Canvas<'_>) -> R) -> R {
        let read = self.observed();
        let canvas = canvas_of(&self.draft, &self.base, self.page, self.open_folder, read);
        f(&mut self.marks, &canvas)
    }

    /// The scene the marks are made and drawn on.
    #[must_use]
    pub fn mark_canvas(&self) -> Canvas<'_> {
        canvas_of(
            &self.draft,
            &self.base,
            self.page,
            self.open_folder,
            self.observed(),
        )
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
        let before = std::mem::replace(&mut self.draft, session.layout().clone());
        self.base = session.base().clone();
        self.lines = changes::lines(&self.base, &self.draft, &self.names);
        let art = &mut self.art;
        each_item(&self.draft, &self.names, |id, label| {
            art.get(&id, &item_key(&id), &label);
        });
        let page = self.page.min(self.draft.pages().len().saturating_sub(1));
        let open = self
            .open_folder
            .filter(|k| find_folder(&self.draft, *k).is_some());
        self.set_screen(page, open);
        self.with_marks(|m, scene| m.synced(&before, scene));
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

    /// Show `page`. A drag in flight loses its aim, which was on the page before: a drop
    /// before the next aim lands nowhere. [`Tidy::turn_page`] aims again at once.
    pub fn set_page(&mut self, page: usize) {
        let last = self.page_count().saturating_sub(1);
        let page = page.min(last);
        if page != self.page {
            self.set_screen(page, None);
            if let Some(c) = self.carry.as_mut() {
                c.aimed = None;
                c.target = None;
                c.preview = None;
                c.refusal = None;
            }
        }
    }

    /// Show `page` from the keyboard. A held icon aims again at the new page, under the same
    /// pointer.
    pub fn turn_page(&mut self, page: usize, tx: &mut Tx) {
        let before = self.page;
        self.set_page(page);
        if self.page != before && self.carry.as_ref().is_some_and(|c| c.lifted) {
            self.retarget(tx, true);
            tx.animated();
        }
    }

    pub fn open_folder_at(&mut self, key: FolderKey) {
        if find_folder(&self.draft, key).is_some() {
            self.set_screen(self.page, Some(key));
        }
    }

    pub fn close_folder(&mut self) {
        self.set_screen(self.page, None);
    }

    /// Show `page`, with the folder `open` open on it. The one place the screen changes: a mark
    /// gesture in flight ends with any change, even one taken back before its release.
    fn set_screen(&mut self, page: usize, open: Option<FolderKey>) {
        if (page, open) != (self.page, self.open_folder) {
            self.page = page;
            self.open_folder = open;
            self.marks.screen_changed();
        }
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
                let open = (self.open_folder != Some(f.key())).then(|| f.key());
                self.set_screen(self.page, open);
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

    pub(crate) fn say(&mut self, text: &'static str, now: f64) {
        self.notice = Some(Notice {
            text,
            due: now + NOTICE_SECONDS,
        });
    }

    // ---- the approval sheet ----------------------------------------------------------------

    /// Open the sheet on the change list, with what a check of the draft finds.
    pub fn review(&mut self) {
        if self.carry.is_some()
            || !self.can_review()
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
                unchecked: unchecked(),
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
                warnings: v.warnings().iter().filter_map(warning_text).collect(),
                problems: Vec::new(),
                unchecked: unchecked(),
            },
            Err(rejection) => {
                let mut labels = std::collections::HashMap::new();
                for layout in [session.base(), draft] {
                    each_item(layout, &self.names, |id, label| {
                        labels.insert(id, label);
                    });
                }
                let label = |id: &ItemId| {
                    labels.get(id).cloned().unwrap_or_else(|| match id {
                        ItemId::Display(d) => self
                            .names
                            .get(d.as_str())
                            .map_or_else(|| d.as_str().to_owned(), |n| n.reveal().to_owned()),
                        _ => "An item".to_owned(),
                    })
                };
                Review {
                    warnings: Vec::new(),
                    problems: rejection
                        .violations()
                        .iter()
                        .map(|v| problem(v, &label))
                        .collect(),
                    unchecked: Vec::new(),
                }
            }
        }
    }

    /// Cancel, or close an ended sheet. A write in flight cannot be cancelled here. A Restore
    /// offer outlives the sheet: the toolbar reaches it again.
    pub fn close_sheet(&mut self) {
        if matches!(
            self.sheet,
            Sheet::Review(_) | Sheet::Request(_) | Sheet::Done(_)
        ) {
            self.sheet = Sheet::Closed;
        }
    }

    /// Open the sheet on the Restore offer again.
    pub fn show_restore(&mut self) {
        if self.carry.is_some() || !matches!(self.sheet, Sheet::Closed) {
            return;
        }
        if let Some(f) = self.offer_sheet() {
            self.show(Sheet::Done(f));
        }
    }

    /// The sheet of the open offer, from the editor's latest read of the phone. Its differences
    /// and its Restore are bound to that read, and only when it is the offer's `seen`, content
    /// and grid: tidy never takes another read as the state the offer showed.
    fn offer_sheet(&self) -> Option<Finish> {
        let a = self.attention.as_ref()?;
        let session = self.session.as_ref()?;
        let read = session.observed();
        let mut f = if a.finish.verdict == Verdict::NeedsAttention {
            a.finish.clone()
        } else {
            finish_for(&tidy_core::Outcome::Failed(
                tidy_core::FailKind::RecoveryRequired(tidy_core::Recovery::Changed),
            ))
        };
        if read != a.offer.seen() {
            let mut moved = finish_moved_offer();
            moved.backup = f.backup;
            return Some(moved);
        }
        // What Restore Backup changes: from the phone now to the backup. Placement by canonical
        // form: keys of folders the write made differ between the backup and a read, so
        // placement lines show only when the canonical forms differ. Then every item whose own
        // keys differ (an app's `bundleVersion`, say), which the canonical form leaves out and a
        // readback still counts.
        let backup = self
            .sent
            .iter()
            .rev()
            .find(|(content, _)| *content == a.offer.backup_content())
            .map(|(_, l)| l);
        f.differences = backup.map_or_else(Vec::new, |backup| {
            let base = session.base();
            let placement = if tidy_core::canon(base) == tidy_core::canon(backup) {
                Vec::new()
            } else {
                changes::lines(base, backup, &self.names)
            };
            placement
                .into_iter()
                .map(|l| l.text)
                .chain(changes::details(base, backup, &self.names))
                .collect()
        });
        f.differences_note = f
            .differences
            .is_empty()
            .then(|| offer_note(backup.is_some()).to_owned());
        f.shows = Some(read);
        f.unchecked = unchecked();
        Some(f)
    }

    /// The Apply button: send the draft the person approved, through the engine.
    pub fn apply(&mut self) {
        if !self.send_armed() || !matches!(&self.sheet, Sheet::Review(r) if r.problems.is_empty()) {
            return;
        }
        let Some(session) = self.session.take() else {
            return;
        };
        let approved = Approval::of(self.backend.udid(), &session);
        self.applying = Some((session.base().clone(), session.layout().clone()));
        self.sent
            .push((session.observed().content, session.base().clone()));
        let extra = self.sent.len().saturating_sub(SENT_KEPT);
        self.sent.drain(..extra);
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
    /// restores by itself, and only over the phone state that sheet shows: the offer's `seen`
    /// (content and grid), which is still the editor's latest read. Otherwise it sends nothing
    /// and shows the offer again from the latest read. The engine checks the phone against
    /// `seen` once more. While a write's journal is open (Check Phone) it does nothing.
    pub fn restore(&mut self) {
        let Sheet::Done(f) = &self.sheet else { return };
        if f.verdict != Verdict::NeedsAttention || self.unchecked || !self.send_armed() {
            return;
        }
        let (Some(a), Some(session)) = (&self.attention, &self.session) else {
            return;
        };
        let seen = a.offer.seen();
        if f.shows != Some(seen) || session.observed() != seen {
            if let Some(again) = self.offer_sheet() {
                self.show(Sheet::Done(again));
            }
            return;
        }
        let Some(Attention { offer, finish }) = self.attention.take() else {
            return;
        };
        self.restoring = Some(finish);
        self.engine.restore(RestoreJob { offer });
        self.show(Sheet::Working(Work {
            job: Job::Restore,
            stage: Stage::Checking,
        }));
    }

    /// Keep What's on the Phone: the offer closes in its journal, and writes may go on. While a
    /// write's journal is open (Check Phone) it does nothing.
    pub fn keep(&mut self) {
        if self.unchecked
            || !matches!(&self.sheet, Sheet::Done(f) if f.verdict == Verdict::NeedsAttention)
        {
            return;
        }
        let Some(a) = self.attention.take() else {
            return;
        };
        self.engine.keep(a.offer);
        self.sheet = Sheet::Closed;
    }

    // ---- poll ------------------------------------------------------------------------------

    /// Apply what the engine sent and what the clock owes. `true` when the view must run.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        self.clock = now;
        let mut dirty = false;
        while let Some(event) = self.engine.try_event() {
            dirty |= self.on_event(event);
        }
        dirty |= self.poll_chat(tx);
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
                self.applied(*done);
                true
            }
            Event::Restored(done) => {
                let Restored {
                    mut report,
                    backup_at,
                    journal_open,
                } = *done;
                let offer = report.take_restore_offer();
                // The Restore's own journal gates the choices, not the offer it tried: while it
                // stays open, Check Phone first.
                self.unchecked |= needs_check(&report.outcome, journal_open);
                let finish = finish_from(
                    &report,
                    backup_at.map(time_text),
                    Latest::Holds,
                    Job::Restore,
                );
                let words = self.restoring.take();
                self.attention = offer.map(|offer| Attention {
                    offer,
                    finish: words.unwrap_or_else(|| finish.clone()),
                });
                self.restored = Some(AfterRestore {
                    finish,
                    outcome: report.outcome.clone(),
                    last_read: report.last_read(),
                });
                if let Some(session) = self.session.take() {
                    self.engine.refresh(session);
                }
                true
            }
            Event::Refreshed(done) => {
                self.refreshed(*done);
                true
            }
            Event::Checked(done) => {
                self.checked(*done);
                true
            }
            Event::Recovered(done) => {
                let Reconciled { open, offers, .. } = *done;
                self.unchecked |= open;
                self.take_offers(offers);
                true
            }
            Event::Decided(done) => {
                self.chat_decided(*done);
                true
            }
            Event::Denied(denied) => {
                self.chat_denied(&denied);
                true
            }
            Event::Kept(kept) => {
                match kept {
                    Ok(()) | Err(KeepError::Closed) => {}
                    Err(KeepError::NotRecorded) => {
                        // The offer stays open in its journal: Check Phone brings it back.
                        self.unchecked = true;
                        self.say(
                            "tidy could not record your choice. Click Check Phone.",
                            self.clock,
                        );
                    }
                }
                true
            }
        }
    }
}

impl Tidy {
    fn applied(&mut self, done: Applied) {
        let Applied {
            id: _,
            session,
            mut report,
            backup_at,
            journal_open,
        } = done;
        // The session took the newest read of the window: it is the editor's latest.
        let latest = Latest::of(Some(session.observed()), report.last_read());
        let clips = web_clip_pages(session.base(), &report.outcome);
        self.session = Some(session);
        let offer = report.take_restore_offer();
        self.unchecked |= needs_check(&report.outcome, journal_open);
        let mut finish = with_web_clips(
            finish_from(&report, backup_at.map(time_text), latest, Job::Apply),
            &clips,
            Job::Apply,
        );
        finish.notes.extend(folded_note(report.folded()));
        if let Some((base, approved)) = self.applying.take() {
            finish.lost = changes::lost(&base, &approved, &self.names, report.conflicts());
        }
        self.attention = offer.map(|offer| Attention {
            offer,
            finish: finish.clone(),
        });
        let shown = self
            .offer_sheet()
            .map(|f| Finish {
                lost: finish.lost.clone(),
                ..f
            })
            .unwrap_or(finish);
        self.show(Sheet::Done(shown));
        self.sync();
    }

    /// The read after a Restore. The draft keeps its edits (a refused Restore sent nothing);
    /// the edits it cannot keep over the read are named. The sheet says what the Restore did
    /// and, apart from it, whether this read still shows that state.
    fn refreshed(&mut self, done: Refreshed) {
        let Refreshed { session, loaded } = done;
        let read = loaded.is_ok().then(|| session.observed());
        // `base` and `draft` still hold the layouts from before the read.
        let (lost, folded) = match &loaded {
            Ok(r) => (
                changes::lost(&self.base, &self.draft, &self.names, &r.conflicts),
                folded_note(r.folded),
            ),
            Err(_) => (Vec::new(), None),
        };
        self.session = Some(session);
        self.sync();
        if loaded.is_err() {
            // What the phone shows after the Restore is not known: read it before anything else.
            self.unchecked = true;
        }
        let mut finish = self.restored.take().map(|w| {
            let mut f = with_web_clips(
                with_latest(
                    w.finish,
                    &w.outcome,
                    Latest::of(read, w.last_read),
                    Job::Restore,
                ),
                &web_clip_pages(&self.base, &w.outcome),
                Job::Restore,
            );
            if loaded.is_err() {
                f.notes
                    .push("tidy could not read the phone again after the restore.".to_owned());
            }
            f
        });
        // A Restore that did not land leaves its offer open: show it again, from the
        // read just made.
        if let Some(mut again) = self.offer_sheet() {
            if let Some(f) = &finish {
                again.notes.insert(0, format!("{} {}", f.title, f.detail));
            }
            finish = Some(again);
        }
        if let Some(mut f) = finish {
            f.lost = lost;
            f.notes.extend(folded);
            self.show(Sheet::Done(f));
        }
    }

    fn checked(&mut self, done: Checked) {
        let Checked {
            session,
            reconciled,
            loaded,
        } = done;
        // The check's own read, the latest: an outcome stands only if it still shows its
        // state, content and grid.
        let read = loaded.is_ok().then(|| session.observed());
        self.session = Some(session);
        let Reconciled {
            open,
            closed,
            offers,
        } = reconciled;
        let last = closed.last();
        let latest = Latest::of(read, last.and_then(|c| c.holds));
        let mut finish = finish_checked(last.map(|c| &c.outcome), latest, open);
        match &loaded {
            // `base` and `draft` still hold the layouts from before the check.
            Ok(r) => {
                finish.lost = changes::lost(&self.base, &self.draft, &self.names, &r.conflicts);
                finish.notes.extend(folded_note(r.folded));
            }
            Err(_) => finish
                .notes
                .push("tidy could not read the Home Screen after the check.".to_owned()),
        }
        self.unchecked = open || loaded.is_err();
        let made_here = last.is_some_and(|c| {
            matches!(
                c.outcome,
                tidy_core::Outcome::Failed(tidy_core::FailKind::RecoveryRequired(_))
            )
        });
        self.take_offers(offers);
        if made_here && let Some(a) = self.attention.as_mut() {
            a.finish = finish.clone();
        }
        // An offer is shown over the check's own read only: a check whose read failed keeps
        // its words, since what the phone shows is not known.
        let shown = match self.offer_sheet() {
            Some(f) if !open && loaded.is_ok() => Finish {
                lost: finish.lost.clone(),
                notes: finish.notes.clone(),
                ..f
            },
            _ => finish,
        };
        self.show(Sheet::Done(shown));
        self.sync();
    }

    /// The offers the journals hold open now replace the editor's: it shows the newest.
    fn take_offers(&mut self, offers: Vec<RestoreOffer>) {
        let Some(offer) = offers.into_iter().last() else {
            self.attention = None;
            return;
        };
        let finish = match self.attention.take() {
            Some(a) if a.offer == offer => a.finish,
            _ => finish_for(&tidy_core::Outcome::Failed(
                tidy_core::FailKind::RecoveryRequired(tidy_core::Recovery::Changed),
            )),
        };
        self.attention = Some(Attention { offer, finish });
    }
}

/// Why an offer lists no move of Restore Backup: `known`, whether tidy holds the backup's
/// layout from this run.
fn offer_note(known: bool) -> &'static str {
    if known {
        "The phone’s icons, order and grid read the same as the backup’s. Restore Backup still sends it, with the parts listed below."
    } else {
        "tidy has no record of the backup’s layout from this run, so it cannot list what Restore Backup changes."
    }
}

/// For each web clip `outcome` let pass, its page in `read`, from 0.
fn web_clip_pages(read: &Layout, outcome: &Outcome) -> Vec<Option<usize>> {
    web_clips_added(outcome)
        .into_iter()
        .map(|d| {
            let id = ItemId::Display(d);
            read.pages()
                .iter()
                .position(|p| p.tiles().iter().any(|t| t.id() == id))
        })
        .collect()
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

/// The marks' scene: the draft on screen with its page and open folder, and the phone's read.
fn canvas_of<'a>(
    draft: &'a Layout,
    phone: &'a Layout,
    page: usize,
    open_folder: Option<FolderKey>,
    read: Option<PhoneRead>,
) -> Canvas<'a> {
    let open = open_folder.and_then(|k| find_folder(draft, k)).map(|f| {
        (
            f.key(),
            geo::panel_rect(f.icons().count(), geo::folder_cols(draft.grid())),
        )
    });
    Canvas {
        layout: draft,
        page,
        open,
        phone,
        read,
    }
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
