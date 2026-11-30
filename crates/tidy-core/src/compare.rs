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
//!    them: [`Verdict::Inconclusive`] (G9). The tolerance is no evidence the write landed.
//! 4. `read` matches `expect` with tolerances and `before` does not: [`Verdict::Match`] with the
//!    tolerances listed.
//! 5. Anything else: [`Verdict::Mismatch`], with a [`PitfallHint`] where the signature is known.
//!
//! The tolerances (each one is off unless its conditions hold):
//!
//! - Widgets reflowed (P25): on one page, the non-widget items keep their order and the widgets
//!   are the same multiset.
//! - Single widget id (P26): a configured single widget with no id on one side matches. Two
//!   different ids do not. Stacks compare every element id.
//! - A stray web clip (P25, G8) is dropped from the read only when it is unique (its id is a plain
//!   display id, not an anonymous one), absent from `before` and `expect`, on a page that exists
//!   in `expect`, and the page count equals the target's. A web clip in the dock or in a folder
//!   is never tolerated.
//! - An app installed during the write (C7, narrow): a loose app on a page that is absent from
//!   `before`, `expect`, the inventory the write used, and its `ignored` list. An app in
//!   `ignored` always fails: it is the P1/P2 signature. [`AddedApps::Never`] turns this off.
//!   There is no "any" mode: it would hide P1/P2.
//! - Offloaded icons (G6): an offloaded icon that was added is never tolerated, because the
//!   inventory cannot confirm it. If its id is in `ignored` it is the P1/P2 signature as well.
//!
//! The dock is exact, the page count is exact after empty pages are dropped (P17), and so is the
//! order, apart from the tolerances.

use std::collections::HashSet;
use std::sync::Arc;

use crate::canon::{
    Canon, CanonKey, KindTag, SingleId, canon, non_empty, screen_order, single_widget_id, tile_key,
};
use crate::id::{BundleId, DisplayId, ItemId};
use crate::item::{IconKind, Tile, WidgetBody};
use crate::layout::{Layout, Page};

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
    /// answers "the phone now holds the target". See [`Verdict::holds_target`].
    Match {
        tolerated: Vec<Tolerance>,
        unverified: Vec<Unverifiable>,
    },
    /// `read` equals `before`: the write did not land (yet).
    Unchanged,
    /// `read` is within a tolerance of the target, but `before` is too (G9). The read is no
    /// evidence that the write landed. Poll again. At the last attempt treat it as `Unchanged`.
    /// Never roll back on it and never call it verified.
    Inconclusive {
        tolerated: Vec<Tolerance>,
    },
    Mismatch(Vec<Mismatch>),
}

impl Verdict {
    /// `true` only for [`Verdict::Match`]: the phone now holds the target.
    ///
    /// This is the gate for [`Session::readback_after_apply`](crate::Session::readback_after_apply),
    /// which matches page and folder keys against the draft. It is right only when the phone
    /// holds the draft. `Match` means that (G9 keeps a read that could be `before` out of it). A
    /// tolerated difference (a stray web clip, reflowed widgets) is listed in `tolerated`, and the
    /// read still carries the draft's pages and folders, so key matching holds. `Unchanged`,
    /// `Inconclusive` and `Mismatch` do not: the phone may hold `before` or a third state, so
    /// call `Session::reread` for those.
    pub fn holds_target(&self) -> bool {
        matches!(self, Verdict::Match { .. })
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
    let unverified = || unverified(expect);

    if rc == ec {
        return Verdict::Match {
            tolerated: Vec::new(),
            unverified: unverified(),
        };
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
        used,
        p,
    };
    if let Ok(found) = cx.match_layouts(read, &rc, true) {
        let tolerated = found.into_tolerances();
        // G9: if `before` is also within the tolerances of the target, this read proves nothing.
        if cx.match_layouts(before, &bc, false).is_ok() {
            return Verdict::Inconclusive { tolerated };
        }
        return Verdict::Match {
            tolerated,
            unverified: unverified(),
        };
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
                CanonKey::Other { id, .. } => {
                    out.insert(id.clone());
                }
            }
        }
    }
    let mut out = HashSet::new();
    walk(c.dock(), &mut out);
    c.pages().iter().for_each(|p| walk(p, &mut out));
    out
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
    /// For a single widget: the id it answers to (`uniqueIdentifier`, else the selection).
    single: Option<SingleId>,
}

impl Entry {
    fn new(t: &Tile) -> Self {
        Self {
            key: tile_key(t),
            widget: matches!(t, Tile::Widget(_)),
            single: match t {
                Tile::Widget(w) => single_widget_id(w),
                _ => None,
            },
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
    let (Some(x), Some(y)) = (&a.single, &b.single) else {
        return false;
    };
    let same_core = match (&a.key, &b.key) {
        (
            CanonKey::Widget {
                id: i1,
                size: s1,
                kind: k1,
                container: c1,
                elements: e1,
                ..
            },
            CanonKey::Widget {
                id: i2,
                size: s2,
                kind: k2,
                container: c2,
                elements: e2,
                ..
            },
        ) => i1 == i2 && s1 == s2 && k1 == k2 && c1 == c2 && e1 == e2,
        _ => false,
    };
    same_core && (x.0.is_none() || y.0.is_none() || x == y)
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
}

struct Cx<'a> {
    expect: &'a Layout,
    rc: &'a Canon,
    ec: &'a Canon,
    expect_ids: HashSet<ItemId>,
    before_ids: HashSet<ItemId>,
    used: &'a WriteFacts,
    p: &'a ReadbackPolicy,
}

impl Cx<'_> {
    /// Match `read` against the target with every tolerance. `strays` turns the tolerances for
    /// added items (G8, C7) on. The check of `before` runs without them.
    fn match_layouts(&self, read: &Layout, rc: &Canon, strays: bool) -> Result<Found, ()> {
        if rc.dock() != self.ec.dock() {
            return Err(());
        }
        let rp: Vec<&Page> = non_empty(read).collect();
        let ep: Vec<&Page> = non_empty(self.expect).collect();
        if rp.len() != ep.len() {
            return Err(());
        }
        let mut found = Found::default();
        for (i, (r, e)) in rp.iter().zip(&ep).enumerate() {
            self.match_page(i, r, e, read, strays, &mut found)?;
        }
        Ok(found)
    }

    fn stray(&self, t: &Tile) -> Option<Stray> {
        let Tile::Icon(icon) = t else {
            return None;
        };
        let ItemId::Display(d) = icon.id() else {
            return None;
        };
        if self.expect_ids.contains(icon.id()) || self.before_ids.contains(icon.id()) {
            return None;
        }
        match icon.kind() {
            IconKind::WebClip => Some(Stray::WebClip(d.clone())),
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

    fn match_page(
        &self,
        index: usize,
        r: &Page,
        e: &Page,
        read: &Layout,
        strays: bool,
        found: &mut Found,
    ) -> Result<(), ()> {
        let mut page = Found::default();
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
        found.reflowed.append(&mut page.reflowed);
        found.web_clips.append(&mut page.web_clips);
        found.widget_ids.append(&mut page.widget_ids);
        found.apps.append(&mut page.apps);
        Ok(())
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
                    .match_page(i, r, e, read, true, &mut Found::default())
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
        if let Site::PageCount { .. } = at {
            let truncated = cx.rc.pages().len() < cx.ec.pages().len()
                && cx.ec.pages().starts_with(cx.rc.pages());
            return truncated.then_some(PitfallHint::PagesTruncated);
        }

        // P5: a folder of the target is gone and no folder of that name is in the read.
        let folder_gone = exp.iter().any(|k| {
            matches!(k, CanonKey::Folder { name, .. }
                if !act.contains(k) && !self.read_folders.contains(name))
        });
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
                if !cx.expect_ids.contains(id) && cx.before_ids.contains(id))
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
    let mut left: Vec<&CanonKey> = b.iter().collect();
    a.iter().all(|k| {
        left.iter()
            .position(|x| *x == k)
            .map(|i| left.swap_remove(i))
            .is_some()
    })
}

/// Match the entries of one page (the read side already has its strays removed).
fn match_entries(page: usize, r: &[Entry], e: &[Entry], found: &mut Found) -> Result<(), ()> {
    if r.len() != e.len() {
        return Err(());
    }
    if r.iter().zip(e).all(|(a, b)| relaxed_eq(a, b)) {
        for (a, b) in r.iter().zip(e) {
            if a.key != b.key
                && let Some(id) = b.widget_display()
            {
                found.widget_ids.push(id.clone());
            }
        }
        return Ok(());
    }

    // Widgets reflowed: the other items keep their order, the widgets are the same multiset.
    let rest = |v: &[Entry]| -> Vec<CanonKey> {
        v.iter()
            .filter(|x| !x.widget)
            .map(|x| x.key.clone())
            .collect()
    };
    if rest(r) != rest(e) {
        return Err(());
    }
    let rw: Vec<usize> = (0..r.len()).filter(|&i| r[i].widget).collect();
    let ew: Vec<usize> = (0..e.len()).filter(|&i| e[i].widget).collect();
    if rw.len() != ew.len() {
        return Err(());
    }
    // Pair exact keys first, then keys that differ only in a missing id.
    let mut taken = vec![false; ew.len()];
    let mut pair: Vec<Option<usize>> = vec![None; rw.len()];
    for relaxed in [false, true] {
        for (ri, &rpos) in rw.iter().enumerate() {
            if pair[ri].is_some() {
                continue;
            }
            let hit = ew.iter().enumerate().position(|(ei, &epos)| {
                !taken[ei]
                    && if relaxed {
                        relaxed_eq(&r[rpos], &e[epos])
                    } else {
                        r[rpos].key == e[epos].key
                    }
            });
            if let Some(ei) = hit {
                taken[ei] = true;
                pair[ri] = Some(ei);
            }
        }
    }
    let mut moved = Vec::new();
    let mut ids = Vec::new();
    for (ri, &rpos) in rw.iter().enumerate() {
        let ei = pair[ri].ok_or(())?;
        let epos = ew[ei];
        if let Some(id) = e[epos].widget_display() {
            if rpos != epos {
                moved.push((epos, id.clone()));
            }
            if r[rpos].key != e[epos].key {
                ids.push(id.clone());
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
    found.widget_ids.extend(ids);
    Ok(())
}
