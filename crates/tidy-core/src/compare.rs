//! The readback comparator (O§6, spec §8, G6, G8, G9, C7).
//!
//! [`compare`] answers one question after a write: what does the phone hold now? It takes the
//! layout just read (`read`), the layout the write meant to produce (`expect`, the target), the
//! layout read before the write (`before`), and what the write sent ([`WriteFacts`]).
//!
//! The order of the checks is part of the contract:
//!
//! 1. `read` equals `expect` (canonical form, [`canon`]): [`Verdict::Match`] with no tolerance.
//! 2. `read` equals `before`: [`Verdict::Unchanged`] (G9). This comes before every tolerance.
//! 3. `read` matches `expect` only with tolerances, and `before` also matches `expect` with
//!    them, or two widgets with one display id can pair up more than one way:
//!    [`Verdict::Inconclusive`] (G9). The tolerance is no evidence the write landed.
//! 4. `read` matches `expect` with tolerances and `before` does not: [`Verdict::Match`] with the
//!    tolerances listed.
//! 5. Anything else: [`Verdict::Mismatch`], with a [`PitfallHint`] where the signature is known.
//!
//! Unmodeled content is exact. A page that holds something decode does not fully model (see
//! [`canon`]: a bare string, an opaque tile, a widget-like entry in a folder, an empty or
//! malformed folder page, an icon of unknown kind) compares by its canonical keys alone, which
//! carry the raw content of what is not modeled. No tolerance applies to it. The dock is always
//! exact, and so are the top-level entries decode does not know.
//!
//! The tolerances, on fully modeled pages only (each one is off unless its conditions hold):
//!
//! - Widgets reflowed (P25): on one page, the non-widget items keep their order and the widgets
//!   are the same multiset.
//! - Single widget id (P26): a configured single widget with no id on one side matches. Two
//!   different ids do not, wherever they come from (`uniqueIdentifier`, else the selection).
//!   Stacks compare every element id. When two widgets share a display id and each side has an
//!   id the other lacks, the pairing is a guess: `Inconclusive`.
//! - A stray web clip (P25, G8) is dropped from the read only when its id occurs once in the
//!   whole read, never in `before` or `expect`, it is on a page that exists in `expect`, and the
//!   page count equals the target's. Ids are counted over everything each layout holds: every
//!   item as it was sent (also a copy that repeated and so reads as anonymous), and every id in
//!   unmodeled content, bare strings included. A web clip in the dock or in a folder is never
//!   tolerated.
//! - An app installed during the write (C7, narrow): a loose app on a page whose id is in
//!   neither `before` nor `expect` (counted as for a web clip), nor in the inventory the write
//!   used and its `ignored` list. An app in `ignored` always fails: it is the P1/P2 signature.
//!   [`AddedApps::Never`] turns this off. There is no "any" mode: it would hide P1/P2.
//! - Offloaded icons (G6): an offloaded icon that was added is never tolerated, because the
//!   inventory cannot confirm it. If its id is in `ignored` it is the P1/P2 signature as well.
//!
//! The page count is exact after empty pages are dropped (P17), and so is the order, apart from
//! the tolerances.
//!
//! The pure [`compare`] proves nothing about a session.
//! [`Session::compare_readback`](crate::Session::compare_readback) runs it on a reply against the session's draft, and its
//! `Match` carries a [`TargetHeld`] proof. With it
//! [`Session::readback_after_apply`](crate::Session::readback_after_apply) gives every page and
//! folder of the read the key of the draft page or folder it matched.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::canon::{Canon, CanonKey, KindTag, WidgetKey, canon, non_empty, screen_order, tile_key};
use crate::id::{BundleId, DisplayId, ItemId};
use crate::item::{
    DockTile, Folder, Icon, IconKind, Tile, WidgetBody, WidgetSize, icon_display_id,
    widget_display_id,
};
use crate::layout::{Exact, Grid, Layout, Page};
use crate::raw::RawReply;

/// What the write sent that the comparator needs. PR 6's `WirePayload` supplies both sets.
///
/// - `ignored`: the `ignored` list of the payload (P1 to P4).
/// - `inventory`: every bundle id of the inventory used to build `ignored`, of any type.
///   `ignored` is part of it. An app that is in neither was installed after that inventory was
///   read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteFacts {
    ignored: HashSet<BundleId>,
    inventory: HashSet<BundleId>,
}

impl WriteFacts {
    /// `ignored` is added to `inventory`.
    pub fn new(
        ignored: impl IntoIterator<Item = BundleId>,
        inventory: impl IntoIterator<Item = BundleId>,
    ) -> Self {
        let ignored: HashSet<BundleId> = ignored.into_iter().collect();
        let mut inventory: HashSet<BundleId> = inventory.into_iter().collect();
        inventory.extend(ignored.iter().cloned());
        Self { ignored, inventory }
    }

    pub fn ignored(&self) -> &HashSet<BundleId> {
        &self.ignored
    }

    pub fn inventory(&self) -> &HashSet<BundleId> {
        &self.inventory
    }

    fn is_ignored(&self, id: &str) -> bool {
        BundleId::parse(id).is_ok_and(|b| self.ignored.contains(&b))
    }
}

/// What to do with an app on a page that the target does not hold (C7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AddedApps {
    /// Never tolerate an added app.
    Never,
    /// Tolerate an app installed while the write ran. The default.
    #[default]
    InstalledDuringWrite,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadbackPolicy {
    pub added_apps: AddedApps,
}

impl ReadbackPolicy {
    /// No added app is tolerated.
    pub fn strict() -> Self {
        Self {
            added_apps: AddedApps::Never,
        }
    }
}

/// The result of one readback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The phone holds the target, within the listed tolerances. This is the only verdict that
    /// answers "the phone now holds the target". See [`Verdict::holds_target`]. `held` is what
    /// [`Session::readback_after_apply`](crate::Session::readback_after_apply) needs. Only
    /// [`Session::compare_readback`](crate::Session::compare_readback) sets it. The pure
    /// [`compare`] knows no session and no reply, so its `held` is `None`.
    Match {
        tolerated: Vec<Tolerance>,
        unverified: Vec<Unverifiable>,
        held: Option<TargetHeld>,
    },
    /// `read` equals `before`: the write did not land (yet).
    Unchanged,
    /// `read` is within a tolerance of the target, but `before` is too (G9), or two widgets with
    /// one display id can pair up more than one way. The read is no evidence that the write
    /// landed. Poll again. At the last attempt treat it as `Unchanged`. Never roll back on it
    /// and never call it verified.
    Inconclusive {
        tolerated: Vec<Tolerance>,
    },
    Mismatch(Vec<Mismatch>),
}

impl Verdict {
    /// `true` only for [`Verdict::Match`]: the phone now holds the target.
    ///
    /// `Match` (G9 keeps a read that could be `before` out of it) is the only verdict that lets
    /// the read take the draft's page and folder keys, through its `held` proof. `Unchanged`,
    /// `Inconclusive` and `Mismatch` do not: the phone may hold `before` or a third state, so
    /// call `Session::reread` for those.
    pub fn holds_target(&self) -> bool {
        matches!(self, Verdict::Match { .. })
    }

    /// The proof of a [`Verdict::Match`] from a session, else `None`.
    pub fn held(&self) -> Option<&TargetHeld> {
        match self {
            Verdict::Match { held, .. } => held.as_ref(),
            _ => None,
        }
    }
}

/// Proof that [`Session::compare_readback`](crate::Session::compare_readback) matched one
/// reply against one draft of one session.
///
/// In a `Match` the pages and folders of the read correspond to the target's by position: the
/// page count and the dock are exact, folders keep their order on a page, and a tolerance only
/// adds icons or moves widgets. A tolerated page can still differ in its members (a stray web
/// clip), so matching keys by members could give it a new key.
/// [`Session::readback_after_apply`](crate::Session::readback_after_apply) takes the keys by
/// position instead. So the proof binds the exact inputs: the SHA-256 of the reply bytes, the
/// grid, the session, and the draft revision. The revision goes up on every edit, undo, redo
/// and read, and never goes down, so no other reply, grid or draft can use it, also not a
/// draft that an undo and a new edit made equal to the matched one.
#[derive(Clone, Debug, PartialEq)]
pub struct TargetHeld {
    reply: [u8; 32],
    grid: Arc<Grid>,
    session: u64,
    revision: u64,
}

// `Grid` is plain data whose `==` is reflexive (raw dictionaries compare with `same_repr`).
impl Eq for TargetHeld {}

impl TargetHeld {
    pub(crate) fn new(reply: &RawReply, grid: Arc<Grid>, session: u64, revision: u64) -> Self {
        Self {
            reply: Sha256::digest(reply.bytes()).into(),
            grid,
            session,
            revision,
        }
    }

    /// Whether this proof is for exactly these inputs.
    pub(crate) fn is_for(
        &self,
        reply: &RawReply,
        grid: &Grid,
        session: u64,
        revision: u64,
    ) -> bool {
        self.session == session
            && self.revision == revision
            && *self.grid == *grid
            && self.reply == <[u8; 32]>::from(Sha256::digest(reply.bytes()))
    }
}

/// An accepted difference between the read and the target (spec §8.1, §8.2, C7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tolerance {
    /// P25. `page` is the 0-based position among non-empty pages. `ids` are the widgets that sit
    /// at another position in the read.
    WidgetsReflowed { page: usize, ids: Vec<DisplayId> },
    /// P25, G8. Not in `expect`, not in `before`.
    WebClipsAdded(Vec<DisplayId>),
    /// P26. A single widget whose `uniqueIdentifier` is missing on one side, or the id comes from
    /// another field. Two different ids are a mismatch.
    SingleWidgetIdMissing(Vec<DisplayId>),
    /// C7, narrow.
    AppInstalledDuringWrite(Vec<BundleId>),
}

/// A property of the target that a readback cannot check (spec §8.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unverifiable {
    /// The target pins cells. A read never shows gaps or pins (P18).
    Pins,
    /// Hidden pages read as normal (P20). Always listed.
    HiddenPages,
    /// The target has a stack with a chosen element (P14).
    StackSelection,
}

/// Where a mismatch is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    /// The top-level entries decode does not know (G3).
    TopLevel,
    Dock,
    /// 0-based position among non-empty pages.
    Page(usize),
    /// The page counts differ. `expected` and `actual` count non-empty pages.
    PageCount {
        expected: usize,
        actual: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    pub at: Site,
    pub expected: Vec<CanonKey>,
    pub actual: Vec<CanonKey>,
    pub hint: Option<PitfallHint>,
}

/// A known failure signature. Costs nothing at runtime and names a cause in a real-phone run.
/// The rules are heuristics `[inf]`: a hint is a lead, not a proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PitfallHint {
    /// P1 to P4: apps from `used.ignored`, or unlisted apps at the end, are on a page.
    LibraryAppsAppended,
    /// P5: a folder of the target is gone from the read.
    FolderVanished,
    /// P10: a web clip or web app of `before` that the target dropped is back.
    WebItemReturned,
    /// P11: an app new to the screen is missing from the whole read.
    HelperDropped,
    /// P15: the read has fewer pages, and they equal the first pages of the target.
    PagesTruncated,
    /// P19: a pinned page of the target holds the same items in another order.
    GapsClosedOnPinnedPage,
}

/// Compare a readback with the target. See the module docs for the order of the checks.
pub fn compare(
    read: &Layout,
    expect: &Layout,
    before: &Layout,
    used: &WriteFacts,
    p: &ReadbackPolicy,
) -> Verdict {
    let rc = canon(read);
    let ec = canon(expect);
    let bc = canon(before);
    let matched = |tolerated| Verdict::Match {
        tolerated,
        unverified: unverified(expect),
        held: None,
    };

    if rc == ec {
        return matched(Vec::new());
    }
    if rc == bc {
        return Verdict::Unchanged;
    }

    let cx = Cx {
        expect,
        rc: &rc,
        ec: &ec,
        expect_ids: ids(&ec),
        before_ids: ids(&bc),
        read_census: census(read),
        expect_census: census(expect),
        before_census: census(before),
        used,
        p,
    };
    if let Ok(found) = cx.match_layouts(read, &rc, true) {
        let ambiguous = found.ambiguous;
        let tolerated = found.into_tolerances();
        // G9: if `before` is also within the tolerances of the target, this read proves nothing.
        if ambiguous || cx.match_layouts(before, &bc, false).is_ok() {
            return Verdict::Inconclusive { tolerated };
        }
        return matched(tolerated);
    }
    Verdict::Mismatch(cx.mismatches(read))
}

fn unverified(expect: &Layout) -> Vec<Unverifiable> {
    let mut out = Vec::new();
    if non_empty(expect).any(|p| !p.pins().is_empty()) {
        out.push(Unverifiable::Pins);
    }
    out.push(Unverifiable::HiddenPages);
    let stack_choice = non_empty(expect).flat_map(Page::tiles).any(|t| {
        matches!(
            t,
            Tile::Widget(w) if matches!(w.body(), WidgetBody::Stack { selected: Some(_), .. })
        )
    });
    if stack_choice {
        out.push(Unverifiable::StackSelection);
    }
    out
}

// ---- ids -----------------------------------------------------------------------------------

/// Every item id of a canonical form: leaves, folder children and widgets.
fn ids(c: &Canon) -> HashSet<ItemId> {
    fn walk(keys: &[CanonKey], out: &mut HashSet<ItemId>) {
        for k in keys {
            match k {
                CanonKey::Folder { pages, .. } => pages.iter().for_each(|p| walk(p, out)),
                CanonKey::Widget { id, .. } => {
                    out.insert(ItemId::Display(id.clone()));
                }
                CanonKey::Other { id, .. } | CanonKey::Opaque { id, .. } => {
                    out.insert(id.clone());
                }
                CanonKey::Exact(_) => {}
            }
        }
    }
    let mut out = HashSet::new();
    walk(c.dock(), &mut out);
    c.pages().iter().for_each(|p| walk(p, &mut out));
    out
}

/// How many times each id occurs in `l`, over everything it holds (G8, C7): the display id
/// each item was sent with, read from its raw dictionary (also for an item that decode made
/// anonymous because its id repeats), and every id in the raw content of a container decode
/// does not fully model, bare strings included (see [`Exact`]). The comparator asks "is this id
/// unique in the read" and "was it in `before` or the target at all" here.
fn census(l: &Layout) -> HashMap<DisplayId, usize> {
    fn add(out: &mut HashMap<DisplayId, usize>, d: Option<DisplayId>) {
        if let Some(d) = d {
            *out.entry(d).or_default() += 1;
        }
    }
    fn exact(out: &mut HashMap<DisplayId, usize>, e: &Exact) {
        for d in e.ids.iter() {
            add(out, Some(d.clone()));
        }
    }
    fn folder(out: &mut HashMap<DisplayId, usize>, f: &Folder) {
        for i in f.icons() {
            add(out, icon_display_id(i.raw()));
        }
    }
    let mut out = HashMap::new();
    if let Some(e) = l.top_exact() {
        exact(&mut out, e);
    }
    match l.dock_exact() {
        Some(e) => exact(&mut out, e),
        None => {
            for t in l.dock() {
                match t {
                    DockTile::Icon(i) => add(&mut out, icon_display_id(i.raw())),
                    DockTile::Folder(f) => folder(&mut out, f),
                }
            }
        }
    }
    for p in l.pages() {
        if let Some(e) = &p.exact {
            exact(&mut out, e);
            continue;
        }
        for t in p.tiles() {
            match t {
                Tile::Icon(i) => add(&mut out, icon_display_id(i.raw())),
                Tile::Folder(f) => folder(&mut out, f),
                Tile::Widget(w) => add(&mut out, Some(w.display().clone())),
                Tile::Opaque(o) => add(&mut out, widget_display_id(o.raw())),
            }
        }
    }
    out
}

/// A page that holds something decode does not fully model. It compares by its canonical keys
/// alone, with no tolerance (see the module docs).
fn exact_page(p: &Page) -> bool {
    let unknown = |i: &Icon| matches!(i.kind(), IconKind::Unknown);
    p.exact.is_some()
        || p.tiles().iter().any(|t| match t {
            Tile::Opaque(_) => true,
            Tile::Icon(i) => unknown(i),
            Tile::Folder(f) => f.icons().any(unknown),
            Tile::Widget(_) => false,
        })
}

fn folder_names(c: &Canon) -> HashSet<Arc<str>> {
    let mut out = HashSet::new();
    for k in c.dock().iter().chain(c.pages().iter().flatten()) {
        if let CanonKey::Folder { name, .. } = k {
            out.insert(name.clone());
        }
    }
    out
}

// ---- the matcher ---------------------------------------------------------------------------

/// A tile of a page, with what the widget rules need.
struct Entry {
    key: CanonKey,
    widget: bool,
}

impl Entry {
    fn new(t: &Tile) -> Self {
        Self {
            key: tile_key(t),
            widget: matches!(t, Tile::Widget(_)),
        }
    }

    fn widget_display(&self) -> Option<&DisplayId> {
        match &self.key {
            CanonKey::Widget { id, .. } => Some(id),
            _ => None,
        }
    }
}

/// Equal, or two single widgets that differ only in an id one of them lacks (P26).
fn relaxed_eq(a: &Entry, b: &Entry) -> bool {
    if a.key == b.key {
        return true;
    }
    match (&a.key, &b.key) {
        (
            CanonKey::Widget {
                id: i1,
                size: s1,
                kind: k1,
                container: c1,
                body: WidgetKey::Single(x),
            },
            CanonKey::Widget {
                id: i2,
                size: s2,
                kind: k2,
                container: c2,
                body: WidgetKey::Single(y),
            },
        ) => i1 == i2 && s1 == s2 && k1 == k2 && c1 == c2 && (x.is_none() || y.is_none()),
        _ => false,
    }
}

/// A tolerated stray, found on a read page.
enum Stray {
    WebClip(DisplayId),
    App(BundleId),
}

/// What the tolerances accepted.
#[derive(Default)]
struct Found {
    reflowed: Vec<Tolerance>,
    web_clips: Vec<DisplayId>,
    widget_ids: Vec<DisplayId>,
    apps: Vec<BundleId>,
    /// Two widgets with one display id paired up one way of several (see [`ambiguous`]).
    ambiguous: bool,
}

impl Found {
    fn into_tolerances(self) -> Vec<Tolerance> {
        let mut out = self.reflowed;
        if !self.web_clips.is_empty() {
            out.push(Tolerance::WebClipsAdded(self.web_clips));
        }
        if !self.widget_ids.is_empty() {
            out.push(Tolerance::SingleWidgetIdMissing(self.widget_ids));
        }
        if !self.apps.is_empty() {
            out.push(Tolerance::AppInstalledDuringWrite(self.apps));
        }
        out
    }

    fn append(&mut self, mut page: Found) {
        self.reflowed.append(&mut page.reflowed);
        self.web_clips.append(&mut page.web_clips);
        self.widget_ids.append(&mut page.widget_ids);
        self.apps.append(&mut page.apps);
        self.ambiguous |= page.ambiguous;
    }
}

struct Cx<'a> {
    expect: &'a Layout,
    rc: &'a Canon,
    ec: &'a Canon,
    expect_ids: HashSet<ItemId>,
    before_ids: HashSet<ItemId>,
    /// See [`census`].
    read_census: HashMap<DisplayId, usize>,
    expect_census: HashMap<DisplayId, usize>,
    before_census: HashMap<DisplayId, usize>,
    used: &'a WriteFacts,
    p: &'a ReadbackPolicy,
}

impl Cx<'_> {
    /// Match `read` against the target with every tolerance. `strays` turns the tolerances for
    /// added items (G8, C7) on. The check of `before` runs without them.
    fn match_layouts(&self, read: &Layout, rc: &Canon, strays: bool) -> Result<Found, ()> {
        if rc.top() != self.ec.top() || rc.dock() != self.ec.dock() {
            return Err(());
        }
        let rp: Vec<&Page> = non_empty(read).collect();
        let ep: Vec<&Page> = non_empty(self.expect).collect();
        if rp.len() != ep.len() {
            return Err(());
        }
        let mut found = Found::default();
        for (i, (r, e)) in rp.iter().zip(&ep).enumerate() {
            let keys = (&rc.pages()[i][..], &self.ec.pages()[i][..]);
            found.append(self.match_page(i, (r, e), keys, read, strays)?);
        }
        Ok(found)
    }

    fn stray(&self, t: &Tile) -> Option<Stray> {
        let Tile::Icon(icon) = t else {
            return None;
        };
        let d = icon_display_id(icon.raw())?;
        // Unique in the whole read, and absent from `before` and the target, under any id.
        if self.read_census.get(&d) != Some(&1)
            || self.expect_census.contains_key(&d)
            || self.before_census.contains_key(&d)
        {
            return None;
        }
        match icon.kind() {
            IconKind::WebClip => Some(Stray::WebClip(d)),
            IconKind::App { bundle }
                if self.p.added_apps == AddedApps::InstalledDuringWrite
                    && !self.used.ignored.contains(bundle)
                    && !self.used.inventory.contains(bundle) =>
            {
                Some(Stray::App(bundle.clone()))
            }
            // G6: an offloaded icon is not confirmed by the inventory, so it is never a stray.
            _ => None,
        }
    }

    /// Match one read page against one target page. `keys` are their canonical keys.
    fn match_page(
        &self,
        index: usize,
        (r, e): (&Page, &Page),
        (rk, ek): (&[CanonKey], &[CanonKey]),
        read: &Layout,
        strays: bool,
    ) -> Result<Found, ()> {
        let mut page = Found::default();
        if exact_page(r) || exact_page(e) {
            return if rk == ek { Ok(page) } else { Err(()) };
        }
        let mut read_entries = Vec::new();
        for t in screen_order(read.grid(), r) {
            match strays.then(|| self.stray(t)).flatten() {
                Some(Stray::WebClip(d)) => page.web_clips.push(d),
                Some(Stray::App(b)) => page.apps.push(b),
                None => read_entries.push(Entry::new(t)),
            }
        }
        let expect_entries: Vec<Entry> = screen_order(self.expect.grid(), e)
            .into_iter()
            .map(Entry::new)
            .collect();
        match_entries(index, &read_entries, &expect_entries, &mut page)?;
        Ok(page)
    }

    // ---- mismatches and hints ----------------------------------------------------------

    fn mismatches(&self, read: &Layout) -> Vec<Mismatch> {
        let read_ids = ids(self.rc);
        let read_folders = folder_names(self.rc);
        let rp: Vec<&Page> = non_empty(read).collect();
        let ep: Vec<&Page> = non_empty(self.expect).collect();
        let hx = HintCx {
            cx: self,
            read_ids,
            read_folders,
            last_read_page: rp.len().checked_sub(1),
        };
        let mut out = Vec::new();

        if self.rc.top() != self.ec.top() {
            out.push(hx.mismatch(Site::TopLevel, &[], &[], None));
        }
        if self.rc.dock() != self.ec.dock() {
            out.push(hx.mismatch(Site::Dock, self.ec.dock(), self.rc.dock(), None));
        }
        if rp.len() != ep.len() {
            let site = Site::PageCount {
                expected: ep.len(),
                actual: rp.len(),
            };
            out.push(hx.mismatch(site, &[], &[], None));
        }
        for i in 0..rp.len().max(ep.len()) {
            let expected = self.ec.pages().get(i).map_or(&[][..], Vec::as_slice);
            let actual = self.rc.pages().get(i).map_or(&[][..], Vec::as_slice);
            if let (Some(r), Some(e)) = (rp.get(i), ep.get(i))
                && self
                    .match_page(i, (r, e), (actual, expected), read, true)
                    .is_ok()
            {
                continue;
            }
            let pinned = ep.get(i).is_some_and(|p| !p.pins().is_empty());
            out.push(hx.mismatch(Site::Page(i), expected, actual, Some(pinned)));
        }
        out
    }
}

struct HintCx<'a, 'b> {
    cx: &'a Cx<'b>,
    read_ids: HashSet<ItemId>,
    read_folders: HashSet<Arc<str>>,
    last_read_page: Option<usize>,
}

impl HintCx<'_, '_> {
    fn mismatch(
        &self,
        at: Site,
        expected: &[CanonKey],
        actual: &[CanonKey],
        pinned: Option<bool>,
    ) -> Mismatch {
        Mismatch {
            at,
            expected: expected.to_vec(),
            actual: actual.to_vec(),
            hint: self.hint(at, expected, actual, pinned.unwrap_or(false)),
        }
    }

    fn hint(
        &self,
        at: Site,
        exp: &[CanonKey],
        act: &[CanonKey],
        pinned: bool,
    ) -> Option<PitfallHint> {
        let cx = self.cx;
        match at {
            Site::TopLevel => return None,
            Site::PageCount { .. } => {
                let truncated = cx.rc.pages().len() < cx.ec.pages().len()
                    && cx.ec.pages().starts_with(cx.rc.pages());
                return truncated.then_some(PitfallHint::PagesTruncated);
            }
            Site::Dock | Site::Page(_) => {}
        }

        // P5: a folder of the target is gone and no folder of that name is in the read.
        let folder_gone = exp.iter().any(
            |k| matches!(k, CanonKey::Folder { name, .. } if !self.read_folders.contains(name)),
        );
        if folder_gone {
            return Some(PitfallHint::FolderVanished);
        }

        // P1 to P4: an app the target does not hold, from `ignored` or trailing the last page.
        let extra_app = |k| extra_app(k, &cx.expect_ids);
        let from_ignored = act
            .iter()
            .filter_map(extra_app)
            .any(|id| matches!(id, ItemId::Display(d) if cx.used.is_ignored(d.as_str())));
        let trailing = matches!(at, Site::Page(i) if Some(i) == self.last_read_page)
            && act.last().and_then(extra_app).is_some();
        if from_ignored || trailing {
            return Some(PitfallHint::LibraryAppsAppended);
        }

        // P10: a web clip or web app the target dropped is back.
        let web_back = act.iter().any(|k| {
            matches!(k, CanonKey::Other { kind: KindTag::WebClip | KindTag::WebApp, id }
                if !cx.expect_ids.contains(id)
                    && (cx.before_ids.contains(id)
                        || matches!(id, ItemId::Display(d)
                            if cx.before_census.contains_key(d)
                                && !cx.expect_census.contains_key(d))))
        });
        if web_back {
            return Some(PitfallHint::WebItemReturned);
        }

        // P11: an app new to the screen is nowhere in the read.
        let dropped = exp.iter().any(|k| {
            matches!(k, CanonKey::Other { kind: KindTag::App | KindTag::Offloaded, id }
                if !self.read_ids.contains(id) && !cx.before_ids.contains(id))
        });
        if dropped {
            return Some(PitfallHint::HelperDropped);
        }

        // P19: a pinned page with the same items in another order.
        (pinned && same_multiset(exp, act)).then_some(PitfallHint::GapsClosedOnPinnedPage)
    }
}

/// An app or offloaded icon the target does not hold.
fn extra_app<'k>(k: &'k CanonKey, expect_ids: &HashSet<ItemId>) -> Option<&'k ItemId> {
    match k {
        CanonKey::Other {
            kind: KindTag::App | KindTag::Offloaded,
            id,
        } if !expect_ids.contains(id) => Some(id),
        _ => None,
    }
}

fn same_multiset(a: &[CanonKey], b: &[CanonKey]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut left: HashMap<&CanonKey, isize> = HashMap::new();
    for k in a {
        *left.entry(k).or_default() += 1;
    }
    for k in b {
        *left.entry(k).or_default() -= 1;
    }
    left.values().all(|n| *n == 0)
}

/// Match the entries of one page (the read side already has its strays removed).
fn match_entries(page: usize, r: &[Entry], e: &[Entry], found: &mut Found) -> Result<(), ()> {
    if r.len() != e.len() {
        return Err(());
    }
    // In place, or widgets reflowed. Either way `pairs` holds the widget pairs.
    let pairs = if r.iter().zip(e).all(|(a, b)| relaxed_eq(a, b)) {
        (0..r.len())
            .filter(|&i| r[i].widget)
            .map(|i| (i, i))
            .collect()
    } else {
        reflow_pairs(r, e)?
    };
    let mut moved = Vec::new();
    for &(rpos, epos) in &pairs {
        if let Some(id) = e[epos].widget_display() {
            if rpos != epos {
                moved.push((epos, id.clone()));
            }
            if r[rpos].key != e[epos].key {
                found.widget_ids.push(id.clone());
            }
        }
    }
    moved.sort_by_key(|(epos, _)| *epos);
    if !moved.is_empty() {
        found.reflowed.push(Tolerance::WidgetsReflowed {
            page,
            ids: moved.into_iter().map(|(_, id)| id).collect(),
        });
    }
    found.ambiguous |= ambiguous(r, e, &pairs);
    Ok(())
}

/// The fields a relaxed widget pair must share: all but the id of a single widget (P26).
type RelaxKey<'k> = (
    &'k DisplayId,
    WidgetSize,
    Option<&'k Arc<str>>,
    Option<&'k BundleId>,
);

fn relax_key(k: &CanonKey) -> Option<RelaxKey<'_>> {
    match k {
        CanonKey::Widget {
            id,
            size,
            kind,
            container,
            body: WidgetKey::Single(_),
        } => Some((id, *size, kind.as_ref(), container.as_ref())),
        _ => None,
    }
}

/// Widgets reflowed: the other items keep their order and the widgets are the same multiset.
/// Pairs each read widget with a target widget: exact keys first, then keys that differ only in
/// a missing id. Returns `(read position, target position)` for every widget.
fn reflow_pairs(r: &[Entry], e: &[Entry]) -> Result<Vec<(usize, usize)>, ()> {
    fn rest(v: &[Entry]) -> impl Iterator<Item = &CanonKey> {
        v.iter().filter(|x| !x.widget).map(|x| &x.key)
    }
    if !rest(r).eq(rest(e)) {
        return Err(());
    }
    let rw: Vec<usize> = (0..r.len()).filter(|&i| r[i].widget).collect();
    let ew: Vec<usize> = (0..e.len()).filter(|&i| e[i].widget).collect();
    if rw.len() != ew.len() {
        return Err(());
    }
    let mut taken = vec![false; e.len()];
    let mut pair: Vec<Option<usize>> = vec![None; rw.len()];
    let mut exact: HashMap<&CanonKey, VecDeque<usize>> = HashMap::new();
    for &epos in &ew {
        exact.entry(&e[epos].key).or_default().push_back(epos);
    }
    for (ri, &rpos) in rw.iter().enumerate() {
        if let Some(epos) = exact.get_mut(&r[rpos].key).and_then(VecDeque::pop_front) {
            taken[epos] = true;
            pair[ri] = Some(epos);
        }
    }
    let mut relaxed: HashMap<RelaxKey<'_>, Vec<usize>> = HashMap::new();
    for &epos in &ew {
        if let Some(k) = relax_key(&e[epos].key) {
            relaxed.entry(k).or_default().push(epos);
        }
    }
    for (ri, &rpos) in rw.iter().enumerate() {
        if pair[ri].is_some() {
            continue;
        }
        let hit = relax_key(&r[rpos].key)
            .and_then(|k| relaxed.get(&k))
            .and_then(|b| {
                b.iter()
                    .copied()
                    .find(|&epos| !taken[epos] && relaxed_eq(&r[rpos], &e[epos]))
            });
        if let Some(epos) = hit {
            taken[epos] = true;
            pair[ri] = Some(epos);
        }
    }
    rw.into_iter()
        .zip(pair)
        .map(|(rpos, p)| p.map(|epos| (rpos, epos)).ok_or(()))
        .collect()
}

/// A pair that matched only because one side lacks the id, of a display id that two widgets
/// share, where each side knows an id the other does not. Target `[a, none]` and read
/// `[none, b]` pair up, but so could `a` with the read's `none` and `b` with the target's.
fn ambiguous(r: &[Entry], e: &[Entry], pairs: &[(usize, usize)]) -> bool {
    let relaxed: HashSet<&DisplayId> = pairs
        .iter()
        .filter(|&&(rpos, epos)| r[rpos].key != e[epos].key)
        .filter_map(|&(_, epos)| e[epos].widget_display())
        .collect();
    relaxed.into_iter().any(|d| {
        let known = |v: &[Entry]| -> HashSet<Arc<str>> {
            v.iter()
                .filter_map(|x| match &x.key {
                    CanonKey::Widget {
                        id,
                        body: WidgetKey::Single(Some(u)),
                        ..
                    } if id == d => Some(u.clone()),
                    _ => None,
                })
                .collect()
        };
        let (rk, ek) = (known(r), known(e));
        !rk.is_subset(&ek) && !ek.is_subset(&rk)
    })
}
