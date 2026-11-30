//! `diff`: the changes from one layout to another (O§3).
//!
//! Cost is O(n log n) in the number of items on the pages that differ. A page that both layouts
//! share by `Arc` is skipped: no change can touch it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::{Change, ChangeSet, ItemKind};
use crate::edit::{Container, Place};
use crate::id::{Cell, FolderKey, ItemId, PageKey};
use crate::item::{DockTile, Folder, FolderName, Icon, Tile};
use crate::layout::Layout;
use crate::raw::{RawDict, same_key_order};

#[derive(Clone, Debug)]
struct Entry {
    place: Place,
    kind: ItemKind,
    /// The item's dictionary. `None` for a folder: its name and icons are compared apart.
    raw: Option<RawDict>,
}

#[derive(Debug)]
struct FolderInfo {
    name: FolderName,
    /// Ids per folder page, in order.
    pages: Vec<Vec<ItemId>>,
    rest: RawDict,
    key_order: Arc<[String]>,
}

impl FolderInfo {
    /// Whether the dictionary or its key order differs, apart from the name and the icons.
    fn edited(&self, other: &Self) -> bool {
        !same_key_order(&self.key_order, &other.key_order) || !self.rest.unchanged(&other.rest)
    }
}

/// Everything `diff` needs to know about one layout, from one pass over its pages.
#[derive(Debug, Default)]
struct Index {
    /// Items in reading order: dock, then pages, a folder before its icons.
    order: Vec<ItemId>,
    items: HashMap<ItemId, Entry>,
    /// Ids of each container in container order. A position here is `Place::index`.
    lists: HashMap<Container, Vec<ItemId>>,
    list_order: Vec<Container>,
    folders: HashMap<FolderKey, FolderInfo>,
    folder_order: Vec<FolderKey>,
    /// Pins of unlocked pages, in reading order.
    pins: Vec<(ItemId, PageKey, Cell)>,
    pin_map: HashMap<ItemId, (PageKey, Cell)>,
}

impl Index {
    fn build(l: &Layout, skip: &HashSet<PageKey>) -> Self {
        let mut ix = Index::default();
        for (i, t) in l.dock().iter().enumerate() {
            let place = Place {
                container: Container::Dock,
                index: i,
            };
            match t {
                DockTile::Icon(x) => ix.add_icon(x, place),
                DockTile::Folder(f) => ix.add_folder(f, place),
            }
        }
        for p in l.pages() {
            if skip.contains(&p.key()) {
                continue;
            }
            for (i, t) in p.tiles().iter().enumerate() {
                let place = Place {
                    container: Container::Page(p.key()),
                    index: i,
                };
                match t {
                    Tile::Icon(x) => ix.add_icon(x, place),
                    Tile::Folder(f) => ix.add_folder(f, place),
                    Tile::Widget(w) => ix.add(t.id(), place, ItemKind::of(t), Some(w.raw())),
                    Tile::Opaque(o) => ix.add(t.id(), place, ItemKind::of(t), Some(o.raw())),
                }
            }
            if p.lock().is_none() {
                for (id, cell) in p.pins().iter() {
                    ix.pins.push((id.clone(), p.key(), *cell));
                    ix.pin_map.insert(id.clone(), (p.key(), *cell));
                }
            }
        }
        ix
    }

    fn add(&mut self, id: ItemId, place: Place, kind: ItemKind, raw: Option<&RawDict>) {
        let list = self.lists.entry(place.container).or_insert_with(|| {
            self.list_order.push(place.container);
            Vec::new()
        });
        list.push(id.clone());
        self.order.push(id.clone());
        let raw = raw.cloned();
        self.items.insert(id, Entry { place, kind, raw });
    }

    fn add_icon(&mut self, icon: &Icon, place: Place) {
        self.add(
            icon.id().clone(),
            place,
            ItemKind::of_icon(icon),
            Some(icon.raw()),
        );
    }

    fn add_folder(&mut self, f: &Folder, place: Place) {
        self.add(f.id(), place, ItemKind::Folder, None);
        let mut pages = Vec::with_capacity(f.pages().len());
        for (pi, page) in f.pages().iter().enumerate() {
            let mut ids = Vec::with_capacity(page.len());
            for (ii, icon) in page.icons().enumerate() {
                let at = Place {
                    container: Container::Folder {
                        key: f.key(),
                        page: pi,
                    },
                    index: ii,
                };
                self.add_icon(icon, at);
                ids.push(icon.id().clone());
            }
            pages.push(ids);
        }
        self.folder_order.push(f.key());
        self.folders.insert(
            f.key(),
            FolderInfo {
                name: f.name().clone(),
                pages,
                rest: f.rest().clone(),
                key_order: f.key_order.clone(),
            },
        );
    }
}

/// Keys of the pages both layouts hold as the same `Arc`.
fn shared_pages(before: &Layout, after: &Layout) -> HashSet<PageKey> {
    let by_key: HashMap<PageKey, &Arc<crate::layout::Page>> =
        before.pages().iter().map(|p| (p.key(), p)).collect();
    after
        .pages()
        .iter()
        .filter(|p| by_key.get(&p.key()).is_some_and(|b| Arc::ptr_eq(b, p)))
        .map(|p| p.key())
        .collect()
}

/// The icons of one folder that stay where they are. Returns each one with its page.
///
/// Folder pages have no identity, only a position, so the list reads them with one rule: the
/// icons that leave go first. A page that is empty then is dropped, unless an icon that arrives
/// is bound for the page at its place. Then the pages count from 0. Without that rule a page
/// that vanished before a page would shift it, and every icon on it would look moved.
///
/// An icon stays if that count gives its page the page it has in `after`, and it keeps its order
/// among the icons that stay on that page. Making an icon leave can empty a page, or make a page
/// needed, and so shift the count behind it, so this repeats until no icon drops. The answer
/// depends on where it starts. Two starts are tried, and the one that keeps more icons wins.
fn settled_folder_pages(before: &FolderInfo, after: &FolderInfo) -> HashMap<ItemId, usize> {
    let first = settle(before, after, false);
    let second = settle(before, after, true);
    if second.len() > first.len() {
        second
    } else {
        first
    }
}

/// One run of [`settled_folder_pages`]. `same_page` starts with the icons whose page index is
/// the same on both sides, otherwise with every icon that is in both folders.
fn settle(before: &FolderInfo, after: &FolderInfo, same_page: bool) -> HashMap<ItemId, usize> {
    let after_pos: HashMap<&ItemId, (usize, usize)> = after
        .pages
        .iter()
        .enumerate()
        .flat_map(|(p, ids)| ids.iter().enumerate().map(move |(i, id)| (id, (p, i))))
        .collect();
    // Each candidate with its index on its page in `before`.
    let mut pages: Vec<Vec<(&ItemId, usize)>> = before
        .pages
        .iter()
        .enumerate()
        .map(|(bp, p)| {
            p.iter()
                .enumerate()
                .filter(|(_, id)| {
                    after_pos
                        .get(id)
                        .is_some_and(|(ap, _)| !same_page || *ap == bp)
                })
                .map(|(i, id)| (id, i))
                .collect()
        })
        .collect();
    loop {
        let kept: HashSet<&ItemId> = pages.iter().flatten().map(|(id, _)| *id).collect();
        let arrivals: HashSet<usize> = after_pos
            .iter()
            .filter(|(id, _)| !kept.contains(**id))
            .map(|(_, (p, _))| *p)
            .collect();
        let mut out = HashMap::new();
        let mut rank = 0usize;
        let mut changed = false;
        for page in &mut pages {
            if page.is_empty() {
                if arrivals.contains(&rank) {
                    rank += 1;
                }
                continue;
            }
            let n = page.len();
            page.retain(|(id, _)| after_pos[*id].0 == rank);
            // The icons that stay must keep their order: the longest run does.
            let mut by_after: Vec<usize> = (0..page.len()).collect();
            by_after.sort_by_key(|&i| after_pos[page[i].0].1);
            let seq: Vec<usize> = by_after.iter().map(|&i| page[i].1).collect();
            let mut drop = vec![false; page.len()];
            for (&i, keep) in by_after.iter().zip(lis(&seq)) {
                drop[i] = !keep;
            }
            let mut flags = drop.into_iter();
            page.retain(|_| !flags.next().unwrap_or(false));
            changed |= page.len() != n;
            out.extend(page.iter().map(|(id, _)| ((*id).clone(), rank)));
            rank += 1;
        }
        if !changed {
            return out;
        }
    }
}

/// The longest increasing subsequence of `seq`, as a keep flag per element. Patience sort with
/// back pointers. `seq` has no repeats.
fn lis(seq: &[usize]) -> Vec<bool> {
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; seq.len()];
    for (i, &v) in seq.iter().enumerate() {
        let at = tails.partition_point(|&t| seq[t] < v);
        prev[i] = at.checked_sub(1).map(|p| tails[p]);
        if at == tails.len() {
            tails.push(i);
        } else {
            tails[at] = i;
        }
    }
    let mut keep = vec![false; seq.len()];
    let mut cur = tails.last().copied();
    while let Some(i) = cur {
        keep[i] = true;
        cur = prev[i];
    }
    keep
}

fn page_positions(l: &Layout) -> HashMap<PageKey, usize> {
    l.pages()
        .iter()
        .enumerate()
        .map(|(i, p)| (p.key(), i))
        .collect()
}

/// The changes that turn `before` into `after`. See the module docs of [`super`].
///
/// `diff(a, a)` is empty.
pub fn diff(before: &Layout, after: &Layout) -> ChangeSet {
    let skip = shared_pages(before, after);
    let b = Index::build(before, &skip);
    let a = Index::build(after, &skip);
    let mut out = Vec::new();

    item_changes(&a, &b, &mut out);
    leaving(&a, &b, &mut out);
    renames(&a, &b, &mut out);
    page_changes(before, after, &skip, &mut out);
    pin_changes(&a, &b, &mut out);

    let pos_before = page_positions(before);
    let pos_after = page_positions(after);
    out.sort_by_key(|c| sort_key(c, &pos_before, &pos_after));
    ChangeSet { changes: out }
}

/// Items of `after`: new ones, moved ones, and the ones reordered inside their container.
fn item_changes(a: &Index, b: &Index, out: &mut Vec<Change>) {
    // Icons that stay in a folder are the ones that keep their page (see `settled_folder_pages`).
    let mut settled: HashMap<ItemId, usize> = HashMap::new();
    for key in &a.folder_order {
        if let (Some(bf), Some(af)) = (b.folders.get(key), a.folders.get(key)) {
            settled.extend(settled_folder_pages(bf, af));
        }
    }

    // Items in both: moved, or a candidate to stay in place.
    let mut stays: HashSet<&ItemId> = HashSet::new();
    for id in &a.order {
        let ae = &a.items[id];
        let Some(be) = b.items.get(id) else {
            out.push(match (id, ae.kind) {
                (ItemId::Folder(key), _) => Change::FolderCreated {
                    key: *key,
                    name: a.folders[key].name.clone(),
                    at: ae.place,
                },
                (_, ItemKind::App) => Change::FromLibrary {
                    item: id.clone(),
                    to: ae.place,
                },
                (_, kind) => Change::Added {
                    item: id.clone(),
                    kind,
                    to: ae.place,
                },
            });
            continue;
        };
        let same_content = be.kind == ae.kind
            && match (&be.raw, &ae.raw) {
                (Some(x), Some(y)) => x.unchanged(y),
                (None, None) => true,
                _ => false,
            };
        if let ItemId::Folder(key) = id
            && b.folders[key].edited(&a.folders[key])
        {
            out.push(Change::FolderEdited {
                key: *key,
                at: ae.place,
            });
        }
        if !same_content {
            out.push(Change::Edited {
                item: id.clone(),
                kind: ae.kind,
                at: ae.place,
            });
        }
        let same_folder = matches!(
            (be.place.container, ae.place.container),
            (Container::Folder { key: x, .. }, Container::Folder { key: y, .. }) if x == y
        );
        let stay = if same_folder {
            settled.contains_key(id)
        } else {
            be.place.container == ae.place.container
        };
        if stay {
            stays.insert(id);
        } else if be.place.container == ae.place.container {
            out.push(Change::Reordered {
                item: id.clone(),
                kind: ae.kind,
                within: be.place.container,
                from: be.place.index,
                to: ae.place.index,
            });
        } else {
            out.push(Change::Moved {
                item: id.clone(),
                kind: ae.kind,
                from: be.place,
                to: ae.place,
            });
        }
    }

    // Inside one container, the items on the longest increasing run stay. The rest are reordered.
    for c in &a.list_order {
        let ids: Vec<&ItemId> = a.lists[c].iter().filter(|id| stays.contains(*id)).collect();
        let seq: Vec<usize> = ids.iter().map(|id| b.items[*id].place.index).collect();
        for (id, keep) in ids.iter().zip(lis(&seq)) {
            if !keep {
                out.push(Change::Reordered {
                    item: (*id).clone(),
                    kind: a.items[*id].kind,
                    within: *c,
                    from: b.items[*id].place.index,
                    to: a.items[*id].place.index,
                });
            }
        }
    }
}

/// Items only in `before`.
fn leaving(a: &Index, b: &Index, out: &mut Vec<Change>) {
    for id in &b.order {
        if a.items.contains_key(id) {
            continue;
        }
        let be = &b.items[id];
        out.push(match (id, be.kind) {
            (ItemId::Folder(key), _) => Change::FolderDissolved {
                key: *key,
                from: be.place,
            },
            (_, ItemKind::App) => Change::ToLibrary {
                item: id.clone(),
                from: be.place,
            },
            (_, kind) => Change::Removed {
                item: id.clone(),
                kind,
                from: be.place,
            },
        });
    }
}

fn renames(a: &Index, b: &Index, out: &mut Vec<Change>) {
    for key in &a.folder_order {
        if let Some(bf) = b.folders.get(key) {
            let to = &a.folders[key].name;
            if bf.name != *to {
                out.push(Change::FolderRenamed {
                    key: *key,
                    from: bf.name.clone(),
                    to: to.clone(),
                });
            }
        }
    }
}

/// The dock and the pages whose unmodeled raw entries or lock changed, as `replay` sees them
/// ([`Layout::same_untiled_dock`], [`Page::same_untiled`](crate::layout::Page)), the page
/// count, and new pages. `shared` pages are the same `Arc` on both sides.
fn page_changes(before: &Layout, after: &Layout, shared: &HashSet<PageKey>, out: &mut Vec<Change>) {
    if !before.same_untiled_dock(after) {
        out.push(Change::DockEdited);
    }
    if before.pages().len() != after.pages().len() {
        out.push(Change::PageCount {
            from: before.pages().len(),
            to: after.pages().len(),
        });
    }
    let known: HashMap<PageKey, &crate::layout::Page> =
        before.pages().iter().map(|p| (p.key(), &**p)).collect();
    for (i, p) in after.pages().iter().enumerate() {
        match known.get(&p.key()) {
            None => out.push(Change::PageAdded {
                key: p.key(),
                index: i,
            }),
            Some(b) if !shared.contains(&p.key()) && !b.same_untiled(p) => {
                out.push(Change::PageEdited {
                    key: p.key(),
                    index: i,
                });
            }
            Some(_) => {}
        }
    }
}

/// Pin changes. A move clears the pin of the tile that moved (an edit op does), so a pin of an
/// item that moved or left needs no `Unpinned`, and one it has afterwards needs a `Pinned`.
fn pin_changes(a: &Index, b: &Index, out: &mut Vec<Change>) {
    let touched: HashSet<&ItemId> = out
        .iter()
        .filter_map(|c| match c {
            Change::Moved { item, .. }
            | Change::Reordered { item, .. }
            | Change::ToLibrary { item, .. }
            | Change::Removed { item, .. } => Some(item),
            _ => None,
        })
        .collect();
    let mut pins = Vec::new();
    for (id, page, cell) in &a.pins {
        let same = b.pin_map.get(id) == Some(&(*page, *cell));
        if !same || touched.contains(id) {
            pins.push(Change::Pinned {
                item: id.clone(),
                page: *page,
                cell: *cell,
            });
        }
    }
    for (id, page, cell) in &b.pins {
        if touched.contains(id) || !a.items.contains_key(id) || a.pin_map.contains_key(id) {
            continue;
        }
        pins.push(Change::Unpinned {
            item: id.clone(),
            page: *page,
            cell: *cell,
        });
    }
    out.extend(pins);
}

/// Group, container class, container rank, folder page, index, sub-order.
type SortKey = (u8, u8, u64, usize, usize, u8);

fn rank(at: Option<&usize>) -> u64 {
    at.map_or(u64::MAX, |p| u64::try_from(*p).unwrap_or(u64::MAX))
}

fn container_rank(
    c: Container,
    pos_before: &HashMap<PageKey, usize>,
    pos_after: &HashMap<PageKey, usize>,
) -> (u8, u64, usize) {
    match c {
        Container::Dock => (0, 0, 0),
        Container::Page(k) => {
            let at = pos_after.get(&k).or_else(|| pos_before.get(&k));
            (1, rank(at), 0)
        }
        Container::Folder { key, page } => (2, u64::from(key.get()), page),
    }
}

/// Group, container, position. Groups: page count, the edited dock and new and edited pages,
/// placed changes, renames, pins.
fn sort_key(
    c: &Change,
    pos_before: &HashMap<PageKey, usize>,
    pos_after: &HashMap<PageKey, usize>,
) -> SortKey {
    let placed = |p: Place, sub: u8| {
        let (class, rank, folder_page) = container_rank(p.container, pos_before, pos_after);
        (2, class, rank, folder_page, p.index, sub)
    };
    match c {
        Change::PageCount { .. } => (0, 0, 0, 0, 0, 0),
        Change::DockEdited => (1, 0, 0, 0, 0, 0),
        Change::PageAdded { index, .. } => (1, 1, 0, 0, *index, 0),
        Change::PageEdited { index, .. } => (1, 1, 0, 0, *index, 1),
        Change::Moved { to: p, .. }
        | Change::ToLibrary { from: p, .. }
        | Change::FromLibrary { to: p, .. }
        | Change::Removed { from: p, .. }
        | Change::Added { to: p, .. } => placed(*p, 1),
        Change::Edited { at: p, .. } | Change::FolderEdited { at: p, .. } => placed(*p, 2),
        // A folder comes before the icons that land where it was, or go where it is.
        Change::FolderCreated { at: p, .. } | Change::FolderDissolved { from: p, .. } => {
            placed(*p, 0)
        }
        Change::Reordered { within, to, .. } => placed(
            Place {
                container: *within,
                index: *to,
            },
            1,
        ),
        Change::FolderRenamed { key, .. } => (3, 0, u64::from(key.get()), 0, 0, 0),
        Change::Pinned { page, cell, .. } | Change::Unpinned { page, cell, .. } => {
            let at = pos_after.get(page).or_else(|| pos_before.get(page));
            (4, 0, rank(at), 0, usize::from(cell.get()), 0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lis_keeps_the_longest_increasing_run() {
        assert_eq!(lis(&[]), Vec::<bool>::new());
        assert_eq!(lis(&[0, 1, 2]), [true; 3]);
        // One item moved to the front: it is the only one that leaves the run.
        assert_eq!(lis(&[4, 0, 1, 2, 3]), [false, true, true, true, true]);
        // One item moved to the back.
        assert_eq!(lis(&[1, 2, 3, 4, 0]), [true, true, true, true, false]);
        // A reversal keeps one.
        assert_eq!(lis(&[3, 2, 1, 0]).iter().filter(|k| **k).count(), 1);
    }
}
