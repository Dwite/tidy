//! The readback comparator (O§6, spec §8, G6, G8, G9, C7): exact by default, tolerance by
//! named transform.
//!
//! [`Session::compare_readback`](crate::Session::compare_readback) answers one question after a
//! write: what does the phone hold now? It is the only way to judge a reply against a draft:
//! the comparator below is crate-private. It takes the reply just read (`read`), the draft (the
//! layout the write meant to produce, `expect`, the target), the reply read before the write
//! (`before`), and what the write sent ([`WriteFacts`]).
//!
//! It compares raw trees, never a model of them. The target is the tree the write sends,
//! in the top-level form of the read it came from (see `target`). Two trees are equal when every
//! key, every value, the order of every list and the top-level shape are equal. Only two things
//! do not count: the volatile field `iconModDate` (by key, any value type) and the order of
//! keys in a dictionary. Every other date compares exactly.
//!
//! The order of the checks is part of the contract:
//!
//! 1. `read` equals the target: [`Verdict::Match`] with no tolerance.
//! 2. `read` equals `before`: [`Verdict::Unchanged`] (G9). This comes before every tolerance.
//! 3. The named transforms (see `transform`) rewrite the read where each one's precondition
//!    holds exactly, and the trees are compared again. If they are equal, no widget had to move
//!    (also not by a removed stray: every widget of the read as sent sits at the target's cell
//!    for it, under tidy's placement model), and `before` is not equal to the target under the
//!    same transforms: [`Verdict::Match`] with the transforms listed as [`Tolerance`]s.
//! 4. If `before` is also equal under them (G9), the read is equal only once widgets move on
//!    their page, or only when a widget pairing is guessed: [`Verdict::Inconclusive`] with an
//!    [`Unproven`] reason. The tolerance is no evidence the write landed.
//! 5. Anything else: [`Verdict::Mismatch`], with a [`PitfallHint`] where the signature is known.
//!
//! A tree whose top level is not a list of lists, or a dictionary with a list `buttonBar` and a
//! list of lists `iconLists`, takes no transform: it matches only when it is equal.
//!
//! The canonical form ([`canon`](crate::canon())) keys pages and folders across reads (G5) and
//! names what a mismatch holds. It never decides a match.
//!
//! Every `Match` carries a [`TargetHeld`] proof. With it
//! [`Session::readback_after_apply`](crate::Session::readback_after_apply) gives every page and
//! folder of the read the key of the draft page or folder it matched. A judgement made outside
//! a session would be a look at the phone the session never sees, so an older proof would
//! outlive it: there is none. Review round 8 found one, and it does not compile now:
//!
//! ```compile_fail
//! use tidy_core::compare::compare;
//! ```
//!
//! ```compile_fail
//! use tidy_core::compare;
//! let _ = compare;
//! ```

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::canon::{Canon, CanonKey, KindTag, canon, non_empty};
use crate::decode::{Prev, decode};
use crate::id::{BundleId, DisplayId, ItemId, KeyAlloc};
use crate::item::{Tile, WidgetBody};
use crate::layout::{Grid, Layout, Page};
use crate::raw::{RawReply, same_content};
use crate::target::target_tree;
use crate::text::PrivateText;
use crate::transform::{Census, Cx, Outcome, Split, same_list};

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

    pub(crate) fn is_ignored(&self, id: &str) -> bool {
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
    /// [`Session::readback_after_apply`](crate::Session::readback_after_apply) needs.
    Match {
        tolerated: Vec<Tolerance>,
        unverified: Vec<Unverifiable>,
        held: TargetHeld,
    },
    /// `read` equals `before`: the write did not land (yet).
    Unchanged,
    /// `read` is within a tolerance of the target, but `reason` says why that proves nothing.
    /// Poll again. At the last attempt treat it as `Unchanged`. Never roll back on it and never
    /// call it verified.
    Inconclusive {
        tolerated: Vec<Tolerance>,
        reason: Unproven,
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

    /// The proof of a [`Verdict::Match`], else `None`.
    pub fn held(&self) -> Option<&TargetHeld> {
        match self {
            Verdict::Match { held, .. } => Some(held),
            _ => None,
        }
    }
}

/// Why a read within the tolerances of the target is [`Verdict::Inconclusive`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unproven {
    /// G9: `before` is within the same tolerances of the target.
    BeforeToo,
    /// P25: the read is equal only once widgets take other places on their page, or a widget
    /// of the read as sent is not at the target's cell for it (a stray before it moved it), or
    /// that cell cannot be established, or a page of the read or the target does not place
    /// (widget or not: a stray that overflows a page of icons moves an icon). Where SpringBoard puts a widget is inferred, not
    /// measured, so the move is no evidence.
    WidgetsMoved,
    /// Two widgets with one display id can pair up more than one way.
    AmbiguousWidgets,
}

/// Proof that [`Session::compare_readback`](crate::Session::compare_readback) matched one
/// reply against one draft of one session.
///
/// In a `Match` the pages and folders of the read correspond to the target's by position: the
/// page count and the dock are exact, folders keep their order on a page, and a tolerance only
/// adds icons or fills widget ids (a moved widget is never a `Match`). A tolerated page can
/// still differ in its members (a stray web clip), so matching keys by members could give it a
/// new key.
/// [`Session::readback_after_apply`](crate::Session::readback_after_apply) takes the keys by
/// position instead. So the proof binds the exact inputs: the SHA-256 of the reply bytes, the
/// grid, the session, the draft revision and the phone's look. The revision goes up on every
/// edit, undo, redo and read, and never goes down, so no other reply, grid or draft can use it,
/// also not a draft that an undo and a new edit made equal to the matched one. The look is the
/// number of the answer the reply was in [`Looks`](crate::Looks): any answer of the phone
/// since, of any kind, voids the proof.
#[derive(Clone, Debug, PartialEq)]
pub struct TargetHeld {
    reply: [u8; 32],
    grid: Arc<Grid>,
    session: u64,
    revision: u64,
    look: u64,
}

// `Grid` is plain data whose `==` is reflexive (raw dictionaries compare with `same_repr`).
impl Eq for TargetHeld {}

impl TargetHeld {
    /// `reply` is the SHA-256 of the reply bytes, `look` the number of its look.
    pub(crate) fn new(
        reply: [u8; 32],
        grid: Arc<Grid>,
        session: u64,
        revision: u64,
        look: u64,
    ) -> Self {
        Self {
            reply,
            grid,
            session,
            revision,
            look,
        }
    }

    /// Whether this proof is for exactly these inputs. `look` is the number of the last look
    /// when its reply is `reply`, else `None`.
    pub(crate) fn is_for(
        &self,
        reply: &[u8; 32],
        grid: &Grid,
        session: u64,
        revision: u64,
        look: Option<u64>,
    ) -> bool {
        self.session == session
            && self.revision == revision
            && look == Some(self.look)
            && *self.grid == *grid
            && self.reply == *reply
    }
}

/// A named transform that made the read equal to the target (spec §8.1, §8.2, C7). Each one
/// applies only where its precondition holds exactly (see `transform`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tolerance {
    /// P25. `page` is the 0-based position among non-empty pages. `ids` are the widgets that sit
    /// at another position or cell in the read (empty when no cell could be established for an
    /// entry with a display id, or the page that does not place holds no widget). Only ever in [`Verdict::Inconclusive`], never in a `Match`:
    /// see [`Unproven::WidgetsMoved`].
    WidgetsReflowed { page: usize, ids: Vec<DisplayId> },
    /// P25, G8. Not in `expect`, not in `before`, nowhere else in the read.
    WebClipsAdded(Vec<DisplayId>),
    /// P26, P12. A single widget whose `uniqueIdentifier` or `userSelectedElementIdentifier` is
    /// missing on one side. Two different ids are a mismatch.
    SingleWidgetIdMissing(Vec<DisplayId>),
    /// C7, narrow.
    AppInstalledDuringWrite(Vec<BundleId>),
    /// P14. A stack whose `userSelectedElementIdentifier` the phone dropped or changed.
    StackSelectionReset(Vec<DisplayId>),
    /// P17. The read has this many `[]` pages.
    EmptyPagesDropped(usize),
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
    /// The top level: its form, or a top-level entry that is not the dock or a page (G3).
    TopLevel,
    /// The readback grid is not the grid the draft was laid out on. Only
    /// [`Session::compare_readback`](crate::Session::compare_readback) reports it.
    Grid,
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

/// Compare a readback with the target. See the module docs for the order of the checks. A
/// `Match` carries `held`. Only [`Session::compare_readback`](crate::Session::compare_readback)
/// calls this.
pub(crate) fn compare(
    read: &RawReply,
    expect: &Layout,
    before: &RawReply,
    used: &WriteFacts,
    p: ReadbackPolicy,
    held: &TargetHeld,
) -> Verdict {
    let target = target_tree(expect, used);
    let (r, b) = (read.value(), before.value());
    let matched = |tolerated| Verdict::Match {
        tolerated,
        unverified: unverified(expect),
        held: held.clone(),
    };

    if same_content(r, &target) {
        return matched(Vec::new());
    }
    if same_content(r, b) {
        return Verdict::Unchanged;
    }
    let (Some(rs), Some(ts)) = (Split::of(r), Split::of(&target)) else {
        return Verdict::Mismatch(vec![Mismatch {
            at: Site::TopLevel,
            expected: Vec::new(),
            actual: Vec::new(),
            hint: None,
        }]);
    };
    let cx = Cx {
        target: &ts,
        grid: expect.grid(),
        target_census: Census::of(&target),
        before_census: Census::of(b),
        used,
        policy: &p,
    };
    // G9: if `before` is also within the tolerances of the target, a read within them proves
    // nothing.
    let before_too = || {
        Split::of(b)
            .is_some_and(|bs| !matches!(cx.reconcile(&bs, &cx.before_census), Outcome::Differs(_)))
    };
    let unproven = |tolerated, reason| Verdict::Inconclusive { tolerated, reason };
    match cx.reconcile(&rs, &Census::of(r)) {
        Outcome::Equal(tolerated) if before_too() => unproven(tolerated, Unproven::BeforeToo),
        Outcome::Equal(tolerated) => matched(tolerated),
        Outcome::Moved(tolerated) if before_too() => unproven(tolerated, Unproven::BeforeToo),
        Outcome::Moved(tolerated) => unproven(tolerated, Unproven::WidgetsMoved),
        Outcome::Ambiguous(tolerated) => unproven(tolerated, Unproven::AmbiguousWidgets),
        Outcome::Differs(after) => {
            let report = Report {
                cx: &cx,
                read: layout_of(read, expect.grid()),
                expect,
                before: layout_of(before, expect.grid()),
            };
            Verdict::Mismatch(report.mismatches(&after))
        }
    }
}

pub(crate) fn unverified(expect: &Layout) -> Vec<Unverifiable> {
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

/// The layout of a reply, for a mismatch report only. `None` for an error envelope.
fn layout_of(reply: &RawReply, grid: &Arc<Grid>) -> Option<Layout> {
    decode(reply, grid.clone(), Prev::None, &mut KeyAlloc::new())
        .ok()
        .map(|(l, _)| l)
}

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

fn folder_names(c: &Canon) -> HashSet<PrivateText> {
    let mut out = HashSet::new();
    for k in c.dock().iter().chain(c.pages().iter().flatten()) {
        if let CanonKey::Folder { name, .. } = k {
            out.insert(name.clone());
        }
    }
    out
}

// ---- mismatches and hints --------------------------------------------------------------------

/// Where a read that the transforms could not make equal differs, and what it holds there. The
/// canonical keys only name the content: they decide nothing.
struct Report<'a, 'c> {
    cx: &'a Cx<'c>,
    read: Option<Layout>,
    expect: &'a Layout,
    before: Option<Layout>,
}

impl Report<'_, '_> {
    /// `after` is the read after the transforms that applied.
    fn mismatches(&self, after: &Split) -> Vec<Mismatch> {
        let t = self.cx.target;
        let rc = self.read.as_ref().map(canon).unwrap_or_default();
        let ec = canon(self.expect);
        let bc = self.before.as_ref().map(canon).unwrap_or_default();
        let hx = HintCx {
            used: self.cx.used,
            rc: &rc,
            ec: &ec,
            expect_ids: ids(&ec),
            before_ids: ids(&bc),
            read_ids: ids(&rc),
            read_folders: folder_names(&rc),
            target_census: &self.cx.target_census,
            before_census: &self.cx.before_census,
            last_read_page: rc.pages().len().checked_sub(1),
        };
        let pinned: Vec<bool> = non_empty(self.expect)
            .map(|p| !p.pins().is_empty())
            .collect();
        let pinned = |i: usize| pinned.get(i).copied().unwrap_or(false);
        let keys = |c: &Canon, i: usize| c.pages().get(i).map_or(&[][..], Vec::as_slice).to_vec();

        let mut out = Vec::new();
        if !after.same_rest(t) {
            out.push(hx.mismatch(Site::TopLevel, &[], &[], false));
        }
        if !same_list(&after.dock, &t.dock) {
            out.push(hx.mismatch(Site::Dock, ec.dock(), rc.dock(), false));
        }
        if after.pages.len() != t.pages.len() {
            let site = Site::PageCount {
                expected: t.pages.len(),
                actual: after.pages.len(),
            };
            out.push(hx.mismatch(site, &[], &[], false));
        }
        for i in 0..after.pages.len().max(t.pages.len()) {
            if let (Some(a), Some(b)) = (after.pages.get(i), t.pages.get(i))
                && same_list(a, b)
            {
                continue;
            }
            let (expected, actual) = (keys(&ec, i), keys(&rc, i));
            out.push(hx.mismatch(Site::Page(i), &expected, &actual, pinned(i)));
        }
        if out.is_empty() {
            // The trees differ, but no site above shows it. Never let a mismatch go unreported.
            out.push(hx.mismatch(Site::TopLevel, &[], &[], false));
        }
        out
    }
}

struct HintCx<'a, 'c> {
    used: &'a WriteFacts,
    rc: &'a Canon,
    ec: &'a Canon,
    expect_ids: HashSet<ItemId>,
    before_ids: HashSet<ItemId>,
    read_ids: HashSet<ItemId>,
    read_folders: HashSet<PrivateText>,
    target_census: &'a Census<'c>,
    before_census: &'a Census<'c>,
    last_read_page: Option<usize>,
}

impl HintCx<'_, '_> {
    fn mismatch(
        &self,
        at: Site,
        expected: &[CanonKey],
        actual: &[CanonKey],
        pinned: bool,
    ) -> Mismatch {
        Mismatch {
            at,
            expected: expected.to_vec(),
            actual: actual.to_vec(),
            hint: self.hint(at, expected, actual, pinned),
        }
    }

    fn hint(
        &self,
        at: Site,
        exp: &[CanonKey],
        act: &[CanonKey],
        pinned: bool,
    ) -> Option<PitfallHint> {
        let cx = self;
        match at {
            Site::TopLevel | Site::Grid => return None,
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
                            if cx.before_census.contains(d.as_str())
                                && !cx.target_census.contains(d.as_str()))))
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
