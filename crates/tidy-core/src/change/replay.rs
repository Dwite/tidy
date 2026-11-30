//! `replay`: keep the user's edits when the phone changed after the read (O§3).
//!
//! A strict three-way merge of whole parts of the layout. `base` is the read the draft started
//! from, `draft` is that read with the user's edits, and `fresh` is a new read of the phone. The
//! parts are the dock, each page by its key (tiles, pins and lock), each folder by its key (name,
//! dictionary and pages), and the page list (which pages there are, in which order).
//!
//! A part is user-changed when the draft's version differs from the base's, and phone-changed
//! when the fresh version does. Versions compare exactly: item ids, kinds and dictionaries,
//! except the keys the phone rewrites on its own ([`VOLATILE`]). A part one side does not have
//! is a version too, so a page the phone removed is phone-changed. A folder whose key the re-read
//! kept for other icons differs in its pages, so it is phone-changed as well.
//!
//! The result takes each part whole: the draft's version when only the user changed it, the
//! fresh version otherwise. A part both sides changed is a conflict. So is a part the user
//! changed that holds an item the merge cannot tell apart from another one (its identity shows
//! more than once in a read, or it has no display id), when the phone changed anything: a
//! re-read may number such copies differently. A move between parts changes both parts.
//!
//! The result is built by putting the chosen parts together, never by running moves. Then it is
//! checked as a whole. Each part of it must be the version chosen for it, the items on it must be
//! the fresh items plus what the user added and minus what the user removed (by identity, as a
//! count), no identity may show more often than in the fresh read unless only once, and the phone
//! grid must be the draft's. A conflicting part is left as the phone has it, and the rest is kept,
//! when these checks still hold. Otherwise no edit is kept.
//!
//! Conflicts name the changes of `diff(base, draft)` that touch a conflicting part, so the app
//! can show them. A false conflict is the cost of this design: an edit next to any phone change
//! on the same page is not kept. A silently wrong layout is never the result.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use super::{Change, ChangeSet, ItemKind, diff};
use crate::edit::{Container, EditError};
use crate::id::{FolderKey, ItemId, PageKey};
use crate::item::{DockTile, Folder, Icon, Tile};
use crate::layout::{Grid, Layout, Page};
use crate::raw::RawDict;

/// Item keys the phone rewrites without a user edit. Merge ignores them when it compares parts.
const VOLATILE: &[&str] = &["iconModDate"];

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
            Change::FolderCreated { key, at, .. } => {
                vec![Part::Folder(*key), Part::of(at.container)]
            }
            Change::FolderRenamed { key, .. } => vec![Part::Folder(*key)],
            Change::FolderDissolved { key, from } => {
                vec![Part::Folder(*key), Part::of(from.container)]
            }
            Change::PageCount { .. } => vec![Part::Pages],
            Change::PageAdded { key, .. } => vec![Part::Pages, Part::Page(*key)],
            Change::Pinned { page, .. } | Change::Unpinned { page, .. } => vec![Part::Page(*page)],
        }
    }
}

/// A change of the draft that the result does not keep, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub change: Change,
    pub reason: ConflictReason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictReason {
    /// The phone changed this part too.
    BothChanged(Part),
    /// The part holds an item that shows more than once, or has no display id, and the phone
    /// changed the layout: the merge cannot tell which copy is which.
    Ambiguous(Part),
    /// The phone's grid is not the draft's.
    GridChanged,
    /// The merged layout failed a whole-layout check, so no edit was kept.
    Unmergeable,
    /// The new read is view-only: no edit applies. Only [`Session`](crate::Session) reports this.
    BaseRefused(EditError),
}

/// The result of [`replay`]: the layout to use as the new draft, and the user's changes it does
/// not keep. With no conflict, it keeps every change.
#[derive(Clone, Debug, PartialEq)]
pub struct Replayed {
    pub layout: Layout,
    /// In the order of `diff(base, draft)`.
    pub conflicts: Vec<Conflict>,
}

/// Merge the user's edits (`base` to `draft`) into the new read `fresh`. See the module docs.
///
/// `Err` only when `fresh` is view-only.
pub fn replay(base: &Layout, draft: &Layout, fresh: &Layout) -> Result<Replayed, EditError> {
    if let Some(r) = fresh.read_only() {
        return Err(EditError::ReadOnly(r.clone()));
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
    if !same_grid(draft.grid(), fresh.grid()) {
        return Ok(refuse(
            fresh,
            &edits,
            &BTreeMap::new(),
            &ConflictReason::GridChanged,
        ));
    }
    let phone = changed(&all, &b, &f);

    let mut conflicted: BTreeMap<Part, ConflictReason> = BTreeMap::new();
    if !phone.is_empty() {
        let unclear = ambiguous([base, draft, fresh]);
        for p in &user {
            let holds = [&b, &d, &f]
                .iter()
                .any(|side| side.get(p).is_some_and(|v| v.holds_any(&unclear)));
            if holds {
                conflicted.insert(*p, ConflictReason::Ambiguous(*p));
            }
        }
    }
    for p in user.intersection(&phone) {
        conflicted.insert(*p, ConflictReason::BothChanged(*p));
    }

    let chosen: HashMap<Part, View<'_>> = all
        .iter()
        .filter_map(|p| {
            let kept = user.contains(p) && !phone.contains(p) && !conflicted.contains_key(p);
            let side = if kept { &d } else { &f };
            side.get(p).map(|v| (*p, *v))
        })
        .collect();
    let reported = conflicted
        .keys()
        .all(|p| edits.iter().any(|c| Part::touched_by(c).contains(p)));
    match compose(&chosen, fresh.grid()) {
        Some(layout) if reported && sound(&layout, &chosen, &all, [base, draft, fresh]) => {
            Ok(Replayed {
                conflicts: report(&edits, &conflicted, None),
                layout,
            })
        }
        _ => Ok(refuse(
            fresh,
            &edits,
            &conflicted,
            &ConflictReason::Unmergeable,
        )),
    }
}

/// No edit kept: every change is a conflict, with its part's reason when it has one.
fn refuse(
    fresh: &Layout,
    edits: &ChangeSet,
    conflicted: &BTreeMap<Part, ConflictReason>,
    rest: &ConflictReason,
) -> Replayed {
    Replayed {
        layout: fresh.clone(),
        conflicts: report(edits, conflicted, Some(rest)),
    }
}

fn report(
    edits: &ChangeSet,
    conflicted: &BTreeMap<Part, ConflictReason>,
    rest: Option<&ConflictReason>,
) -> Vec<Conflict> {
    edits
        .iter()
        .filter_map(|c| {
            let reason = Part::touched_by(c)
                .iter()
                .find_map(|p| conflicted.get(p))
                .or(rest)?;
            Some(Conflict {
                change: c.clone(),
                reason: reason.clone(),
            })
        })
        .collect()
}

fn same_grid(a: &Grid, b: &Grid) -> bool {
    (
        a.cols,
        a.rows,
        a.dock_slots,
        a.folder_page_slots,
        a.max_pages,
    ) == (
        b.cols,
        b.rows,
        b.dock_slots,
        b.folder_page_slots,
        b.max_pages,
    )
}

// ---- parts ------------------------------------------------------------------------------

/// One side's version of a part.
#[derive(Clone, Copy, Debug)]
enum View<'a> {
    Pages(&'a [Arc<Page>]),
    Dock(&'a [DockTile]),
    Page(&'a Page),
    Folder(&'a Folder),
}

type Parts<'a> = HashMap<Part, View<'a>>;

fn parts(l: &Layout) -> Parts<'_> {
    let mut out = HashMap::new();
    out.insert(Part::Pages, View::Pages(l.pages()));
    out.insert(Part::Dock, View::Dock(l.dock()));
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

/// An item as a part holds it. A folder in the dock or on a page is only its key: its icons and
/// name are the folder's own part.
struct Entry<'a> {
    id: ItemId,
    kind: ItemKind,
    body: Body<'a>,
}

enum Body<'a> {
    Item(&'a RawDict),
    Folder(FolderKey),
}

impl<'a> Entry<'a> {
    fn tile(t: &'a Tile) -> Self {
        let body = match t {
            Tile::Icon(i) => Body::Item(i.raw()),
            Tile::Widget(w) => Body::Item(w.raw()),
            Tile::Opaque(o) => Body::Item(o.raw()),
            Tile::Folder(f) => Body::Folder(f.key()),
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
                body: Body::Folder(f.key()),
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
                (Body::Item(a), Body::Item(b)) => same_raw(a, b),
                (Body::Folder(a), Body::Folder(b)) => a == b,
                _ => false,
            }
    }
}

fn same_raw(a: &RawDict, b: &RawDict) -> bool {
    a == b || a.without_keys(VOLATILE) == b.without_keys(VOLATILE)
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
        (Some(View::Dock(x)), Some(View::Dock(y))) => {
            same_entries(x.iter().map(Entry::dock), y.iter().map(Entry::dock))
        }
        (Some(View::Page(x)), Some(View::Page(y))) => {
            x.lock() == y.lock()
                && x.unmodeled == y.unmodeled
                && sorted_pins(x) == sorted_pins(y)
                && same_entries(
                    x.tiles().iter().map(Entry::tile),
                    y.tiles().iter().map(Entry::tile),
                )
        }
        (Some(View::Folder(x)), Some(View::Folder(y))) => {
            x.name() == y.name()
                && x.key_order() == y.key_order()
                && same_raw(x.rest(), y.rest())
                && x.pages().len() == y.pages().len()
                && x.pages().iter().zip(y.pages()).all(|(p, q)| {
                    same_entries(p.icons().map(Entry::icon), q.icons().map(Entry::icon))
                })
        }
        _ => false,
    }
}

impl View<'_> {
    /// Whether the part itself holds an item with one of `ids` or an anonymous id. A folder in
    /// the dock or on a page counts as its key, not as its icons.
    fn holds_any(&self, ids: &BTreeSet<Ident>) -> bool {
        let hit = |e: &Entry<'_>| matches!(e.id, ItemId::Anon(_)) || ids.contains(&ident(e));
        match self {
            View::Pages(_) => false,
            View::Dock(t) => t.iter().map(Entry::dock).any(|e| hit(&e)),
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
    Shown(ItemKind, Arc<str>),
    Content(ItemKind, u128),
    Folder(FolderKey),
}

fn ident(e: &Entry<'_>) -> Ident {
    let raw = match e.body {
        Body::Item(raw) => raw,
        Body::Folder(k) => return Ident::Folder(k),
    };
    let shown = match e.kind {
        ItemKind::App | ItemKind::WebClip | ItemKind::WebApp | ItemKind::OtherIcon => raw
            .get_str("displayIdentifier")
            .or_else(|| raw.get_str("bundleIdentifier")),
        _ => raw.get_str("displayIdentifier"),
    };
    match shown {
        Some(s) => Ident::Shown(e.kind, Arc::from(s)),
        None => Ident::Content(e.kind, raw.without_keys(VOLATILE).content_hash()),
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

/// The layout made of the chosen parts. `None` when a chosen part names a page or a folder that
/// has no chosen version, or when the result breaks a layout limit.
fn compose(chosen: &HashMap<Part, View<'_>>, grid: &Arc<Grid>) -> Option<Layout> {
    let folder = |key: FolderKey| match chosen.get(&Part::Folder(key)) {
        Some(View::Folder(f)) => Some((*f).clone()),
        _ => None,
    };
    let Some(View::Dock(dock)) = chosen.get(&Part::Dock) else {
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
    Layout::new(grid.clone(), Arc::new(dock), pages).ok()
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
    if !each_as_chosen {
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
