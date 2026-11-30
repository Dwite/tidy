//! The postconditions of [`replay`](super::replay): what each change that applied must have made
//! true in the result. See the module docs of `replay`.

use std::collections::{HashMap, HashSet};

use super::replay::{ConflictReason, known_identity};
use super::scratch::{Loc, Scratch};
use super::{Change, ChangeSet, Intent, ItemKind, subject};
use crate::edit::{Container, Place};
use crate::id::{FolderKey, ItemId, PageKey};
use crate::layout::Layout;

/// The changes that applied (`off` is false for them) and whose postcondition does not hold on
/// `after`, the result of replaying `cs` on `before`, with the reason.
pub(super) fn broken(
    before: &Layout,
    after: &Layout,
    cs: &ChangeSet,
    off: impl Fn(usize) -> bool,
) -> Vec<(usize, ConflictReason)> {
    let check = Check {
        base: Scratch::open(before),
        now: Scratch::open(after),
        after,
        intent: cs.intent(),
        // Items whose change did not apply are where the base has them, not where the target
        // has them: they say nothing about the pages of a folder.
        stuck: cs
            .iter()
            .enumerate()
            .filter(|(i, _)| off(*i))
            .filter_map(|(_, c)| subject(c).map(|(item, _)| item))
            .collect(),
    };
    cs.iter()
        .enumerate()
        .filter(|(i, _)| !off(*i))
        .filter_map(|(i, c)| check.holds(c).err().map(|r| (i, r)))
        .collect()
}

struct Check<'a> {
    base: Scratch,
    now: Scratch,
    after: &'a Layout,
    intent: &'a Intent,
    stuck: HashSet<&'a ItemId>,
}

impl Check<'_> {
    fn holds(&self, c: &Change) -> Result<(), ConflictReason> {
        match c {
            Change::Moved { item, kind, to, .. } | Change::Added { item, kind, to } => {
                self.lands(item, *kind, *to)
            }
            Change::FromLibrary { item, to } => self.lands(item, ItemKind::App, *to),
            Change::Reordered {
                item,
                kind,
                within,
                to,
                ..
            } => self.lands(
                item,
                *kind,
                Place {
                    container: *within,
                    index: *to,
                },
            ),
            Change::ToLibrary { item, .. } => self.gone(item, ItemKind::App),
            Change::Removed { item, kind, .. } => self.gone(item, *kind),
            Change::FolderCreated { key, at, .. } => {
                self.lands(&ItemId::Folder(*key), ItemKind::Folder, *at)
            }
            Change::FolderRenamed { key, to, .. } => {
                let (top, i) = self
                    .now
                    .find_folder(*key)
                    .ok_or(ConflictReason::FolderEmptied)?;
                match self.now.folder(top, i) {
                    Some(f) if f.name == *to => Ok(()),
                    Some(f) => Err(ConflictReason::NameChanged {
                        now: f.name.clone(),
                    }),
                    None => Err(ConflictReason::FolderEmptied),
                }
            }
            Change::FolderDissolved { key, .. } => match self.now.find_folder(*key) {
                Some(_) => Err(ConflictReason::FolderNotEmpty),
                None => Ok(()),
            },
            Change::Pinned { item, page, cell } => {
                let pin = self.pin(item, *page);
                match pin {
                    Some(c) if c == *cell => Ok(()),
                    Some(now) => Err(ConflictReason::PinChanged { now }),
                    None => Err(self
                        .now
                        .locate(item)
                        .map_or(ConflictReason::ItemMissing, |loc| {
                            ConflictReason::Misplaced {
                                at: self.place(loc),
                            }
                        })),
                }
            }
            Change::Unpinned { item, page, .. } => match self.pin(item, *page) {
                Some(now) => Err(ConflictReason::PinChanged { now }),
                None => Ok(()),
            },
            Change::PageAdded { key, .. } => self.page_between(*key),
            Change::PageCount { .. } => Ok(()),
        }
    }

    fn place(&self, loc: Loc) -> Place {
        Place {
            container: self.now.container_of(loc),
            index: super::small(loc.index()),
        }
    }

    fn pin(&self, item: &ItemId, page: PageKey) -> Option<crate::id::Cell> {
        let p = self.after.pages().iter().find(|p| p.key() == page)?;
        p.pins().get(item)
    }

    /// The item is at `to` or before it in its container, the only one with its identity, of
    /// kind `kind`, and in a folder on the page that holds the icons the target has beside it.
    fn lands(&self, item: &ItemId, kind: ItemKind, to: Place) -> Result<(), ConflictReason> {
        let loc = self.now.locate(item).ok_or(ConflictReason::ItemMissing)?;
        let now = self.now.kind_at(loc);
        if now != kind {
            return Err(ConflictReason::KindChanged { now });
        }
        if let Some(id) = self.now.identity_at(loc) {
            let copies = self.now.others(&id, item).len();
            if copies > 0 {
                return Err(ConflictReason::Duplicated { copies: copies + 1 });
            }
        }
        let at = self.place(loc);
        let misplaced = Err(ConflictReason::Misplaced { at });
        if at.container != to.container || at.index > to.index {
            return misplaced;
        }
        if let Container::Folder { key, page } = to.container
            && !self.same_mates(key, page, item)
        {
            return misplaced;
        }
        Ok(())
    }

    /// Every icon of folder `key` that the target and the result both have is on page `page` in
    /// both, or in neither. Without a target (a list not made by `diff`) the page index is all
    /// there is to check.
    fn same_mates(&self, key: FolderKey, page: u8, item: &ItemId) -> bool {
        let (Some(target), Some(result)) =
            (self.intent.folders.get(&key), self.now.folder_pages(key))
        else {
            return true;
        };
        let page = usize::from(page);
        let target_page: HashMap<&ItemId, usize> = target
            .iter()
            .enumerate()
            .flat_map(|(p, ids)| ids.iter().map(move |id| (id, p)))
            .collect();
        result.iter().enumerate().all(|(p, ids)| {
            ids.iter().all(|y| {
                y == item
                    || self.stuck.contains(y)
                    || target_page
                        .get(y)
                        .is_none_or(|&tp| (tp == page) == (p == page))
            })
        })
    }

    /// The item is off screen, and so is every item with its identity. If the base had it, it
    /// was of kind `kind` there: no other item went in its place.
    fn gone(&self, item: &ItemId, kind: ItemKind) -> Result<(), ConflictReason> {
        if let Some(loc) = self.now.locate(item) {
            return Err(ConflictReason::Misplaced {
                at: self.place(loc),
            });
        }
        let was = self.base.locate(item);
        if let Some(loc) = was {
            let now = self.base.kind_at(loc);
            if now != kind {
                return Err(ConflictReason::KindChanged { now });
            }
        }
        let id = was
            .and_then(|loc| self.base.identity_at(loc))
            .or_else(|| known_identity(self.intent, item))
            .ok_or(ConflictReason::ItemMissing)?;
        match self.now.others(&id, item).as_slice() {
            [] => Ok(()),
            [one] => Err(ConflictReason::ItemElsewhere {
                now: self.now.container_of(*one),
            }),
            many => Err(ConflictReason::Duplicated { copies: many.len() }),
        }
    }

    /// A page the list adds has, among the pages both the target and the result have, the same
    /// page before it and after it in both.
    fn page_between(&self, key: PageKey) -> Result<(), ConflictReason> {
        let target = &self.intent.pages;
        let result: Vec<PageKey> = self.after.pages().iter().map(|p| p.key()).collect();
        if target.is_empty() || !result.contains(&key) {
            return Ok(());
        }
        let common = |of: &[PageKey], other: &[PageKey]| -> Vec<PageKey> {
            of.iter().copied().filter(|k| other.contains(k)).collect()
        };
        let neighbours = |order: &[PageKey]| {
            let at = order.iter().position(|k| *k == key);
            at.map(|i| {
                (
                    i.checked_sub(1).map(|j| order[j]),
                    order.get(i + 1).copied(),
                )
            })
        };
        if neighbours(&common(target, &result)) == neighbours(&common(&result, target)) {
            Ok(())
        } else {
            Err(ConflictReason::Misplaced {
                at: Place {
                    container: Container::Page(key),
                    index: 0,
                },
            })
        }
    }
}
