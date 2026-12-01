//! `replay`: keep the user's edits when the phone changed after the read (O§3).
//!
//! A strict three-way merge of whole parts of the layout. `base` is the read the draft started
//! from, `draft` is that read with the user's edits, and `fresh` is a new read of the phone. The
//! parts are the dock, each page by its key (tiles, pins and lock), each folder by its key (name,
//! dictionary, key order and pages), and the page list (which pages there are, in which order).
//! The dock and a page hold each of their folders whole, not by key: a read can give a folder the
//! phone made again under the same name the old folder's key.
//!
//! A view-only layout is refused ([`ReplayRefused`]), as base, draft or new read: it can hold
//! what no part models (an unknown top-level key, a dock entry no dock type holds).
//!
//! A part is user-changed when the draft's version differs from the base's, and phone-changed
//! when the fresh version does. Versions compare exactly: item ids, kinds, and the dictionaries
//! and the raw entries of the dock and of a page (what decode does not model, folders on it
//! included) with key order and value types, except the field the phone
//! rewrites on its own at any depth ([`volatile`](crate::raw::volatile)). A part one
//! side does not have is a version too, so a page the phone removed is phone-changed. A change
//! inside a folder changes the folder and the dock or page that holds it.
//!
//! The result takes each part whole: the draft's version when only the user changed it, the
//! fresh version otherwise. A user-changed part is a conflict, and so comes from `fresh`, when:
//!
//! - the phone changed it too, even to the same version, or a folder it carries. A part carries
//!   a folder that the user moved into it or out of it: the move takes the folder's icons along;
//! - it is a page locked in `fresh`, or a folder on such a page: a locked page stays as the phone
//!   has it;
//! - the phone changed anything, and the part, or a folder it carries, holds an item the merge
//!   cannot tell apart from another one (its identity shows more than once in a read, or it has
//!   no display id): a re-read may number such copies differently;
//! - it is a folder whose dock or page, in any of the three layouts, is a conflict, or the dock
//!   or a page that holds such a folder: a part and the folders it holds come from one side.
//!
//! A move between parts changes both parts.
//!
//! The result is built by putting the chosen parts together, never by running moves. Then it is
//! checked as a whole. Each part of it must be the version chosen for it, every page locked in
//! `fresh` must be in it as `fresh` has it, the items on it must be the fresh items plus what the
//! user added and minus what the user removed (by identity, as a count), no identity may show
//! more often than in the fresh read unless only once, and the phone grid must be the draft's.
//! A conflicting part is left as the phone has it, and the rest is kept, when these checks still
//! hold. Otherwise no edit is kept.
//!
//! Every user-changed part that is a conflict, or that the result does not have as the draft has
//! it, gives a conflict: each change of `diff(base, draft)` that touches it, so the app can show
//! the change, or the part itself when no change does. A change inside a folder touches the dock
//! or page that holds the folder too. A false conflict is the cost of this design: an edit next to
//! any phone change on the same page, or inside a folder on it, is not kept. A silently wrong
//! layout is never the result.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::iter;
use std::sync::Arc;

use super::{Change, ChangeSet, ItemKind, diff};
use crate::edit::Container;
use crate::id::{FolderKey, ItemId, PageKey};
use crate::item::{DockTile, Folder, Icon, Tile, anon_hash};
use crate::layout::{Exact, Grid, Layout, Page, ReadOnly};
use crate::raw::{RawDict, same_key_order};
use crate::text::PrivateText;

/// A part of a layout that the merge takes whole from one side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Part {
    /// Which pages there are, in order.
    Pages,
    Dock,
    Page(PageKey),
    Folder(FolderKey),
}

impl Part {
    fn of(c: Container) -> Self {
        match c {
            Container::Dock => Part::Dock,
            Container::Page(k) => Part::Page(k),
            Container::Folder { key, .. } => Part::Folder(key),
        }
    }

    /// The parts a change of `diff(base, draft)` changes.
    fn touched_by(c: &Change) -> Vec<Part> {
        match c {
            Change::Moved { from, to, .. } => {
                vec![Part::of(from.container), Part::of(to.container)]
            }
            Change::Reordered { within, .. } => vec![Part::of(*within)],
            Change::ToLibrary { from, .. } | Change::Removed { from, .. } => {
                vec![Part::of(from.container)]
            }
            Change::FromLibrary { to, .. } | Change::Added { to, .. } => {
                vec![Part::of(to.container)]
            }
            Change::Edited { at, .. } => vec![Part::of(at.container)],
            Change::FolderCreated { key, at, .. } => {
                vec![Part::Folder(*key), Part::of(at.container)]
            }
            Change::FolderRenamed { key, .. } => vec![Part::Folder(*key)],
            Change::FolderEdited { key, at } => vec![Part::Folder(*key), Part::of(at.container)],
            Change::FolderDissolved { key, from } => {
                vec![Part::Folder(*key), Part::of(from.container)]
            }
            Change::DockEdited => vec![Part::Dock],
            Change::PageCount { .. } => vec![Part::Pages],
            Change::PageAdded { key, .. } => vec![Part::Pages, Part::Page(*key)],
            Change::PageEdited { key, .. } => vec![Part::Page(*key)],
            Change::Pinned { page, .. } | Change::Unpinned { page, .. } => vec![Part::Page(*page)],
        }
    }
}

/// An edit of the draft that the result does not keep, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub lost: Lost,
    pub reason: ConflictReason,
}

/// What a [`Conflict`] does not keep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lost {
    /// A change of `diff(base, draft)`.
    Change(Change),
    /// A part the user changed in a way no change of `diff(base, draft)` names, such as a
    /// folder's dictionary. The result has the phone's version of the part.
    Part(Part),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictReason {
    /// The phone changed this part too.
    BothChanged(Part),
    /// The part holds an item that shows more than once, or has no display id, and the phone
    /// changed the layout: the merge cannot tell which copy is which.
    Ambiguous(Part),
    /// The phone locked this page: tidy writes it only as the phone has it.
    Locked(PageKey),
    /// The phone's grid is not the draft's.
    GridChanged,
    /// The merged layout failed a whole-layout check, so no edit was kept.
    Unmergeable,
    /// [`replay`] refused to merge: a layout it was given is view-only. Only
    /// [`Session`](crate::Session) reports this.
    Refused(ReplayRefused),
}

/// Why [`replay`] merges nothing: one of its three layouts is view-only.
///
/// A view-only layout holds what decode does not model where tidy cannot lock a page (an
/// unknown top-level key, a dock entry no dock type holds) or breaks a limit, and no edit
/// applies to it. A merge into it or out of it could keep only the modeled part and drop the
/// rest without a word, so there is none.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReplayRefused {
    #[error("the base is view-only: {0:?}")]
    Base(ReadOnly),
    #[error("the draft is view-only: {0:?}")]
    Draft(ReadOnly),
    #[error("the new read is view-only: {0:?}")]
    Fresh(ReadOnly),
}

/// The result of [`replay`]: the layout to use as the new draft, and the user's edits it does
/// not keep. With no conflict, it keeps every edit.
#[derive(Clone, Debug, PartialEq)]
pub struct Replayed {
    pub layout: Layout,
    /// Lost changes in the order of `diff(base, draft)`, then lost parts no change names.
    pub conflicts: Vec<Conflict>,
}

/// Merge the user's edits (`base` to `draft`) into the new read `fresh`. See the module docs.
///
/// `Err` when any of the three is view-only (see [`ReplayRefused`]). The new read is checked
/// first, then the draft, then the base.
pub fn replay(base: &Layout, draft: &Layout, fresh: &Layout) -> Result<Replayed, ReplayRefused> {
    let view_only = |l: &Layout| l.read_only().cloned();
    if let Some(r) = view_only(fresh) {
        return Err(ReplayRefused::Fresh(r));
    }
    if let Some(r) = view_only(draft) {
        return Err(ReplayRefused::Draft(r));
    }
    if let Some(r) = view_only(base) {
        return Err(ReplayRefused::Base(r));
    }
    let (b, d, f) = (parts(base), parts(draft), parts(fresh));
    let all: BTreeSet<Part> = b.keys().chain(d.keys()).chain(f.keys()).copied().collect();
    let user: BTreeSet<Part> = changed(&all, &b, &d);
    if user.is_empty() {
        return Ok(Replayed {
            layout: fresh.clone(),
            conflicts: Vec::new(),
        });
    }
    let edits = diff(base, draft);
    let phone = changed(&all, &b, &f);
    let held = [holders(&b), holders(&d), holders(&f)];
    let merge = Merge {
        edits: &edits,
        user: &user,
        phone: &phone,
        held: &held,
        draft: &d,
    };
    if !same_grid(draft.grid(), fresh.grid()) {
        return Ok(Replayed {
            conflicts: merge.report(&f, &BTreeMap::new(), Some(&ConflictReason::GridChanged)),
            layout: fresh.clone(),
        });
    }
    let conflicted = conflicted(&user, &phone, &held, [&b, &d, &f], [base, draft, fresh]);

    let chosen: HashMap<Part, View<'_>> = all
        .iter()
        .filter_map(|p| {
            let kept = user.contains(p) && !phone.contains(p) && !conflicted.contains_key(p);
            let side = if kept { &d } else { &f };
            side.get(p).map(|v| (*p, *v))
        })
        .collect();
    if let Some(layout) = compose(&chosen, fresh)
        && sound(&layout, &chosen, &all, [base, draft, fresh])
    {
        return Ok(Replayed {
            conflicts: merge.report(&parts(&layout), &conflicted, None),
            layout,
        });
    }
    Ok(Replayed {
        conflicts: merge.report(&f, &conflicted, Some(&ConflictReason::Unmergeable)),
        layout: fresh.clone(),
    })
}

/// The conflicts when no edit is kept for `reason`: every change of `diff(base, draft)`, and
/// each user-changed part that the phone changed too, or that `fresh` does not have as the
/// draft has it, and that no change names.
pub(crate) fn refused(
    base: &Layout,
    draft: &Layout,
    fresh: &Layout,
    reason: &ConflictReason,
) -> Vec<Conflict> {
    let (b, d, f) = (parts(base), parts(draft), parts(fresh));
    let all: BTreeSet<Part> = b.keys().chain(d.keys()).chain(f.keys()).copied().collect();
    Merge {
        edits: &diff(base, draft),
        user: &changed(&all, &b, &d),
        phone: &changed(&all, &b, &f),
        held: &[holders(&b), holders(&d), holders(&f)],
        draft: &d,
    }
    .report(&f, &BTreeMap::new(), Some(reason))
}

/// The user-changed parts that must come from `fresh`, each with its reason (see the module
/// docs). The first rule that holds gives the reason: a locked page, then a phone change, then
/// an item the merge cannot tell apart. A part tied to a conflict through a folder it holds, or
/// through the part that holds it, takes that conflict's reason.
fn conflicted(
    user: &BTreeSet<Part>,
    phone: &BTreeSet<Part>,
    held: &[BTreeMap<FolderKey, Part>; 3],
    sides: [&Parts<'_>; 3],
    layouts: [&Layout; 3],
) -> BTreeMap<Part, ConflictReason> {
    let [was, now, _] = held;
    let carried: Vec<(FolderKey, [Part; 2])> = now
        .iter()
        .filter_map(|(k, to)| {
            let from = was.get(k)?;
            (from != to).then_some((*k, [*from, *to]))
        })
        .collect();
    let locked = locked_in(layouts[2]);
    let unclear = if phone.is_empty() {
        BTreeSet::new()
    } else {
        ambiguous(layouts)
    };
    let holds_unclear = |q: &Part| {
        !phone.is_empty()
            && sides
                .iter()
                .any(|side| side.get(q).is_some_and(|v| v.holds_any(&unclear)))
    };
    let mut out = BTreeMap::new();
    for p in user {
        let deps: Vec<Part> = iter::once(*p)
            .chain(
                carried
                    .iter()
                    .filter(|(_, ends)| ends.contains(p))
                    .map(|(k, _)| Part::Folder(*k)),
            )
            .collect();
        let reason = deps
            .iter()
            .find_map(|q| locked.get(q).map(|k| ConflictReason::Locked(*k)))
            .or_else(|| {
                deps.iter()
                    .find(|q| phone.contains(q))
                    .map(|q| ConflictReason::BothChanged(*q))
            })
            .or_else(|| {
                deps.iter()
                    .find(|q| holds_unclear(q))
                    .map(|q| ConflictReason::Ambiguous(*q))
            });
        if let Some(r) = reason {
            out.insert(*p, r);
        }
    }
    tie(&mut out, user, held);
    out
}

/// Spread each conflict to the user-changed parts tied to it, until none is left: a folder and
/// the dock or page that holds it in `base`, `draft` or `fresh`. The result takes a part and the
/// folders it holds from one side, so a conflict in one is a conflict in the other.
fn tie(
    out: &mut BTreeMap<Part, ConflictReason>,
    user: &BTreeSet<Part>,
    held: &[BTreeMap<FolderKey, Part>; 3],
) {
    let mut todo: Vec<Part> = out.keys().copied().collect();
    while let Some(p) = todo.pop() {
        let tied: Vec<Part> = match p {
            Part::Folder(k) => held.iter().filter_map(|h| h.get(&k)).copied().collect(),
            Part::Dock | Part::Page(_) => held
                .iter()
                .flat_map(|h| h.iter().filter(|(_, at)| **at == p))
                .map(|(k, _)| Part::Folder(*k))
                .collect(),
            Part::Pages => Vec::new(),
        };
        for q in tied {
            if user.contains(&q) && !out.contains_key(&q) {
                let reason = out[&p].clone();
                out.insert(q, reason);
                todo.push(q);
            }
        }
    }
}

/// The part that holds each folder: the dock or a page.
fn holders(side: &Parts<'_>) -> BTreeMap<FolderKey, Part> {
    let mut out = BTreeMap::new();
    for (p, v) in side {
        let keys: Vec<FolderKey> = match v {
            View::Dock(t, _) => t
                .iter()
                .filter_map(|t| match t {
                    DockTile::Folder(f) => Some(f.key()),
                    DockTile::Icon(_) => None,
                })
                .collect(),
            View::Page(page) => folders_on(page).map(Folder::key).collect(),
            View::Pages(_) | View::Folder(_) => continue,
        };
        out.extend(keys.into_iter().map(|k| (k, *p)));
    }
    out
}

fn folders_on(page: &Page) -> impl Iterator<Item = &Folder> {
    page.tiles().iter().filter_map(|t| match t {
        Tile::Folder(f) => Some(f),
        _ => None,
    })
}

/// The pages `l` has locked, and the folders on them, each with its page.
fn locked_in(l: &Layout) -> HashMap<Part, PageKey> {
    let mut out = HashMap::new();
    for p in l.pages().iter().filter(|p| p.lock().is_some()) {
        out.insert(Part::Page(p.key()), p.key());
        out.extend(folders_on(p).map(|f| (Part::Folder(f.key()), p.key())));
    }
    out
}

/// What the conflict report needs to know about a merge.
struct Merge<'m, 'a> {
    edits: &'m ChangeSet,
    user: &'m BTreeSet<Part>,
    phone: &'m BTreeSet<Part>,
    /// The part that holds each folder in `base`, `draft` and `fresh`.
    held: &'m [BTreeMap<FolderKey, Part>; 3],
    draft: &'m Parts<'a>,
}

impl Merge<'_, '_> {
    /// The parts a change of `diff(base, draft)` changes: the ones it names, and the dock or
    /// page that holds a folder it names, in `base` or in `draft`.
    fn touched(&self, c: &Change) -> Vec<Part> {
        let mut out = Part::touched_by(c);
        let holders: Vec<Part> = out
            .iter()
            .filter_map(|p| match p {
                Part::Folder(k) => Some(*k),
                _ => None,
            })
            .flat_map(|k| {
                self.held[..2]
                    .iter()
                    .filter_map(move |h| h.get(&k).copied())
            })
            .collect();
        out.extend(holders);
        out
    }

    /// The conflicts of a merge whose layout has the parts `result`. A change of
    /// `diff(base, draft)` is lost when it touches a part in `conflicted`, or always when `rest`
    /// is set (no edit kept). A user-changed part that is in `conflicted`, or that the phone
    /// changed too, or that `result` does not have as the draft has it, and that no lost change
    /// touches, is lost as a part.
    fn report(
        &self,
        result: &Parts<'_>,
        conflicted: &BTreeMap<Part, ConflictReason>,
        rest: Option<&ConflictReason>,
    ) -> Vec<Conflict> {
        let mut out: Vec<Conflict> = Vec::new();
        let mut named: BTreeSet<Part> = BTreeSet::new();
        for c in self.edits {
            let touched = self.touched(c);
            let Some(reason) = touched.iter().find_map(|p| conflicted.get(p)).or(rest) else {
                continue;
            };
            named.extend(touched);
            out.push(Conflict {
                lost: Lost::Change(c.clone()),
                reason: reason.clone(),
            });
        }
        for p in self.user {
            let both = self.phone.contains(p) || conflicted.contains_key(p);
            if named.contains(p)
                || (!both && same(result.get(p).copied(), self.draft.get(p).copied()))
            {
                continue;
            }
            let reason = conflicted.get(p).or(rest).cloned();
            out.push(Conflict {
                lost: Lost::Part(*p),
                reason: reason.unwrap_or(ConflictReason::Unmergeable),
            });
        }
        out
    }
}

fn same_grid(a: &Grid, b: &Grid) -> bool {
    (
        a.cols,
        a.rows,
        a.dock_slots,
        a.folder_page_slots,
        a.folder_max_pages,
        a.max_pages,
    ) == (
        b.cols,
        b.rows,
        b.dock_slots,
        b.folder_page_slots,
        b.folder_max_pages,
        b.max_pages,
    )
}

// ---- parts ------------------------------------------------------------------------------

/// One side's version of a part.
#[derive(Clone, Copy, Debug)]
enum View<'a> {
    Pages(&'a [Arc<Page>]),
    /// The dock's tiles, and its raw entries when decode did not fully model it.
    Dock(&'a [DockTile], Option<&'a Exact>),
    Page(&'a Page),
    Folder(&'a Folder),
}

type Parts<'a> = HashMap<Part, View<'a>>;

fn parts(l: &Layout) -> Parts<'_> {
    let mut out = HashMap::new();
    out.insert(Part::Pages, View::Pages(l.pages()));
    out.insert(Part::Dock, View::Dock(l.dock(), l.dock_exact()));
    let in_dock = l.dock().iter().filter_map(|t| match t {
        DockTile::Folder(f) => Some(f),
        DockTile::Icon(_) => None,
    });
    let on_pages = l
        .pages()
        .iter()
        .flat_map(|p| p.tiles())
        .filter_map(|t| match t {
            Tile::Folder(f) => Some(f),
            _ => None,
        });
    for f in in_dock.chain(on_pages) {
        out.insert(Part::Folder(f.key()), View::Folder(f));
    }
    for p in l.pages() {
        out.insert(Part::Page(p.key()), View::Page(p));
    }
    out
}

fn changed(all: &BTreeSet<Part>, from: &Parts<'_>, to: &Parts<'_>) -> BTreeSet<Part> {
    all.iter()
        .filter(|p| !same(from.get(p).copied(), to.get(p).copied()))
        .copied()
        .collect()
}

/// An item as a part holds it. A folder in the dock or on a page is the whole folder: a read
/// can give the old key to a folder the phone made again.
struct Entry<'a> {
    id: ItemId,
    kind: ItemKind,
    body: Body<'a>,
}

enum Body<'a> {
    Item(&'a RawDict),
    Folder(&'a Folder),
}

impl<'a> Entry<'a> {
    fn tile(t: &'a Tile) -> Self {
        let body = match t {
            Tile::Icon(i) => Body::Item(i.raw()),
            Tile::Widget(w) => Body::Item(w.raw()),
            Tile::Opaque(o) => Body::Item(o.raw()),
            Tile::Folder(f) => Body::Folder(f),
        };
        Self {
            id: t.id(),
            kind: ItemKind::of(t),
            body,
        }
    }

    fn dock(t: &'a DockTile) -> Self {
        match t {
            DockTile::Icon(i) => Self::icon(i),
            DockTile::Folder(f) => Self {
                id: f.id(),
                kind: ItemKind::Folder,
                body: Body::Folder(f),
            },
        }
    }

    fn icon(i: &'a Icon) -> Self {
        Self {
            id: i.id().clone(),
            kind: ItemKind::of_icon(i),
            body: Body::Item(i.raw()),
        }
    }

    fn same(&self, o: &Self) -> bool {
        self.id == o.id
            && self.kind == o.kind
            && match (&self.body, &o.body) {
                (Body::Item(a), Body::Item(b)) => a.unchanged(b),
                (Body::Folder(a), Body::Folder(b)) => a.key() == b.key() && same_folder(a, b),
                _ => false,
            }
    }
}

fn same_entries<'a>(
    a: impl ExactSizeIterator<Item = Entry<'a>>,
    mut b: impl ExactSizeIterator<Item = Entry<'a>>,
) -> bool {
    a.len() == b.len() && a.zip(&mut b).all(|(x, y)| x.same(&y))
}

fn sorted_pins(p: &Page) -> Vec<(ItemId, crate::id::Cell)> {
    let mut v: Vec<_> = p.pins().iter().cloned().collect();
    v.sort();
    v
}

/// Whether two versions of one part are the same.
fn same(a: Option<View<'_>>, b: Option<View<'_>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(View::Pages(x)), Some(View::Pages(y))) => {
            x.iter().map(|p| p.key()).eq(y.iter().map(|p| p.key()))
        }
        (Some(View::Dock(x, xe)), Some(View::Dock(y, ye))) => {
            Exact::both_unchanged(xe, ye)
                && same_entries(x.iter().map(Entry::dock), y.iter().map(Entry::dock))
        }
        (Some(View::Page(x)), Some(View::Page(y))) => {
            x.same_untiled(y)
                && sorted_pins(x) == sorted_pins(y)
                && same_entries(
                    x.tiles().iter().map(Entry::tile),
                    y.tiles().iter().map(Entry::tile),
                )
        }
        (Some(View::Folder(x)), Some(View::Folder(y))) => same_folder(x, y),
        _ => false,
    }
}

/// Whether two versions of one folder are the same: name, dictionary, key order and pages.
fn same_folder(x: &Folder, y: &Folder) -> bool {
    x.name() == y.name()
        && same_key_order(x.key_order(), y.key_order())
        && x.rest().unchanged(y.rest())
        && x.pages().len() == y.pages().len()
        && x.pages()
            .iter()
            .zip(y.pages())
            .all(|(p, q)| same_entries(p.icons().map(Entry::icon), q.icons().map(Entry::icon)))
}

impl View<'_> {
    /// Whether the part itself holds an item with one of `ids` or an anonymous id. A folder in
    /// the dock or on a page counts as its key, not as its icons: the folder's own part holds
    /// them, and a conflict there is one for its dock or page too.
    fn holds_any(&self, ids: &BTreeSet<Ident>) -> bool {
        let hit = |e: &Entry<'_>| matches!(e.id, ItemId::Anon(_)) || ids.contains(&ident(e));
        match self {
            View::Pages(_) => false,
            View::Dock(t, _) => t.iter().map(Entry::dock).any(|e| hit(&e)),
            View::Page(p) => p.tiles().iter().map(Entry::tile).any(|e| hit(&e)),
            View::Folder(f) => f.icons().map(Entry::icon).any(|e| hit(&e)),
        }
    }
}

// ---- identities -------------------------------------------------------------------------

/// What the phone shows an item as: its kind and display id, or, for an item without one, its
/// kind and the content of its dictionary. A folder is its key.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Ident {
    Shown(ItemKind, PrivateText),
    Content(ItemKind, u128),
    Folder(FolderKey),
}

fn ident(e: &Entry<'_>) -> Ident {
    let raw = match e.body {
        Body::Item(raw) => raw,
        Body::Folder(f) => return Ident::Folder(f.key()),
    };
    let shown = match e.kind {
        ItemKind::App | ItemKind::WebClip | ItemKind::WebApp | ItemKind::OtherIcon => raw
            .get_str("displayIdentifier")
            .or_else(|| raw.get_str("bundleIdentifier")),
        _ => raw.get_str("displayIdentifier"),
    };
    match shown {
        Some(s) => Ident::Shown(e.kind, PrivateText::from(s)),
        None => Ident::Content(e.kind, anon_hash(raw)),
    }
}

/// Every item of a layout: the dock, the pages, the folders and their icons.
fn entries(l: &Layout) -> Vec<Entry<'_>> {
    let mut out = Vec::new();
    for t in l.dock() {
        out.push(Entry::dock(t));
        if let DockTile::Folder(f) = t {
            out.extend(f.icons().map(Entry::icon));
        }
    }
    for p in l.pages() {
        for t in p.tiles() {
            out.push(Entry::tile(t));
            if let Tile::Folder(f) = t {
                out.extend(f.icons().map(Entry::icon));
            }
        }
    }
    out
}

/// How many items of each identity a layout shows.
fn counts(l: &Layout) -> HashMap<Ident, usize> {
    let mut out = HashMap::new();
    for e in entries(l) {
        *out.entry(ident(&e)).or_insert(0) += 1;
    }
    out
}

/// Identities the merge cannot follow: shown more than once in any of the layouts, or with no
/// display id.
fn ambiguous(layouts: [&Layout; 3]) -> BTreeSet<Ident> {
    layouts
        .iter()
        .copied()
        .flat_map(counts)
        .filter(|(i, n)| *n > 1 || matches!(i, Ident::Content(..)))
        .map(|(i, _)| i)
        .collect()
}

// ---- the result -------------------------------------------------------------------------

/// The layout made of the chosen parts, on the grid and in the top-level form of `fresh`. `None`
/// when a chosen part names a page or a folder that has no chosen version, or when the result
/// breaks a layout limit.
fn compose(chosen: &HashMap<Part, View<'_>>, fresh: &Layout) -> Option<Layout> {
    let folder = |key: FolderKey| match chosen.get(&Part::Folder(key)) {
        Some(View::Folder(f)) => Some((*f).clone()),
        _ => None,
    };
    // A dock with raw entries comes only from a view-only layout, which `replay` refuses.
    // `Layout::new` would drop them, so such a dock does not compose.
    let Some(View::Dock(dock, None)) = chosen.get(&Part::Dock) else {
        return None;
    };
    let dock = dock
        .iter()
        .map(|t| match t {
            DockTile::Folder(f) => folder(f.key()).map(DockTile::Folder),
            icon @ DockTile::Icon(_) => Some(icon.clone()),
        })
        .collect::<Option<Vec<_>>>()?;
    let Some(View::Pages(list)) = chosen.get(&Part::Pages) else {
        return None;
    };
    let pages = list
        .iter()
        .map(|p| {
            let Some(View::Page(page)) = chosen.get(&Part::Page(p.key())) else {
                return None;
            };
            let tiles = page
                .tiles()
                .iter()
                .map(|t| match t {
                    Tile::Folder(f) => folder(f.key()).map(Tile::Folder),
                    other => Some(other.clone()),
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Arc::new(Page {
                tiles,
                ..(*page).clone()
            }))
        })
        .collect::<Option<Vec<_>>>()?;
    Layout::new(fresh.grid().clone(), Arc::new(dock), pages)
        .ok()
        .map(|l| l.with_form(fresh.form().clone()))
}

/// The whole-layout checks of the module docs.
fn sound(
    result: &Layout,
    chosen: &HashMap<Part, View<'_>>,
    all: &BTreeSet<Part>,
    [base, draft, fresh]: [&Layout; 3],
) -> bool {
    let got = parts(result);
    let each_as_chosen = all
        .iter()
        .chain(got.keys())
        .all(|p| same(got.get(p).copied(), chosen.get(p).copied()));
    let locked_kept = fresh
        .pages()
        .iter()
        .filter(|p| p.lock().is_some())
        .all(|p| result.pages().iter().any(|q| q == p));
    if !each_as_chosen || !locked_kept {
        return false;
    }
    let (was, mine, theirs, got) = (counts(base), counts(draft), counts(fresh), counts(result));
    let n = |m: &HashMap<Ident, usize>, i: &Ident| {
        i64::try_from(m.get(i).copied().unwrap_or(0)).unwrap_or(i64::MAX)
    };
    was.keys()
        .chain(mine.keys())
        .chain(theirs.keys())
        .chain(got.keys())
        .all(|i| {
            let now = n(&got, i);
            now == n(&theirs, i) + n(&mine, i) - n(&was, i) && (now <= 1 || now <= n(&theirs, i))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::KeyAlloc;
    use crate::item::WidgetSize;
    use crate::testkit::{dock, folder, icon, layout, page, unknown, web_clip, wid};

    /// G17: the merge's own identity of an item holds the phone's id as private text, so its
    /// `Debug` shows no id.
    #[test]
    fn an_identity_prints_no_id_of_the_phone() {
        let mut keys = KeyAlloc::new();
        let f = folder(&mut keys, &[&[4, 5]]);
        let l = layout(
            dock(&[1]),
            vec![page(
                &mut keys,
                vec![
                    icon(2),
                    Tile::Icon(web_clip(3)),
                    Tile::Icon(unknown(6)),
                    wid(WidgetSize::Small, 7),
                    Tile::Folder(f),
                ],
            )],
        );
        let idents: Vec<Ident> = entries(&l).iter().map(ident).collect();
        assert!(idents.iter().any(|i| matches!(i, Ident::Shown(..))));
        assert!(idents.iter().any(|i| matches!(i, Ident::Folder(_))));
        for text in [format!("{idents:?}"), format!("{idents:#?}")] {
            assert!(!text.contains("example"), "{text}");
        }
    }
}
