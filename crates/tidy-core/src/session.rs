//! One editing session of one phone: the base (the last layout read from the phone), the draft
//! with its undo and redo, and the only key allocator (G5, O§2.5, O§12).
//!
//! Every read and every edit that makes a page or a folder goes through a [`Session`], so all
//! [`PageKey`](crate::PageKey) and [`FolderKey`](crate::FolderKey) values of a session come from
//! one counter. The counter is not part of an undo entry: undo restores a layout, it never
//! rewinds the counter. So a key is handed out once per session, and an annotation on a page or
//! folder that undo, an edit or a re-read removed stays orphaned. It never attaches to something
//! new.
//!
//! A re-read matches keys against the base, never the draft. The draft can hold anything, for
//! example two pages with their contents swapped. Matching an unchanged phone against it would
//! move every note to the other page. Only [`Session::readback_after_apply`] matches against
//! the draft, because the phone then holds the draft.

use std::sync::Arc;

use crate::change::{Conflict, ConflictReason, Library, diff, replay};
use crate::decode::{DecodeError, DecodeNote, decode};
use crate::edit::{EditError, Place};
use crate::history::History;
use crate::id::{Cell, FolderKey, ItemId, KeyAlloc};
use crate::item::Icon;
use crate::layout::{Grid, Layout};
use crate::raw::RawReply;

/// The layout of one phone while it is edited. See the module docs.
#[derive(Debug)]
pub struct Session {
    keys: KeyAlloc,
    /// The last layout read from the phone. Re-reads match keys against it.
    base: Layout,
    /// The draft: `base` plus the edits, with undo and redo.
    history: History,
}

impl Session {
    /// Start a session from the first read of a phone. The layout is the base and the draft.
    pub fn read(reply: &RawReply, grid: Arc<Grid>) -> Result<(Self, Vec<DecodeNote>), DecodeError> {
        let mut keys = KeyAlloc::new();
        let (layout, notes) = decode(reply, grid, None, &mut keys)?;
        Ok((
            Self {
                keys,
                base: layout.clone(),
                history: History::new(layout),
            },
            notes,
        ))
    }

    /// Read the same phone again, with no write since the last read. Pages and folders that
    /// match the base without ambiguity keep their keys (G5). Others get keys this session never
    /// handed out. The draft does not take part: edits not yet written are not on the phone.
    ///
    /// The phone is the new base and the new draft, so the edits, undo and redo are dropped. To
    /// keep the edits, use [`Session::reread_keeping_edits`]. On `Err` nothing changes.
    pub fn reread(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
    ) -> Result<Vec<DecodeNote>, DecodeError> {
        let base = &self.base;
        let (layout, notes) = self
            .keys
            .attempt(|keys| decode(reply, grid, Some(base), keys))?;
        self.set_base(layout);
        Ok(notes)
    }

    /// Read the phone again and keep the user's edits. This is [`Session::reread`] for an app
    /// that holds a draft the user does not want to lose.
    ///
    /// The draft's edits are the change list `diff(old base, draft)`. The phone is the new base.
    /// The list is replayed onto the new base, and the result is the new draft. The edits that
    /// no longer apply (the app is gone, the page is gone, the item went elsewhere, the page is
    /// full or locked, see [`ConflictReason`]) are not applied, and come back as conflicts for the
    /// app to show. Nothing is applied half way, and nothing is guessed.
    ///
    /// `lib` supplies the apps that the draft brought in from the App Library: the icons that
    /// [`Session::to_library`] gave to the caller. The edits are one undo step: undo goes to the
    /// new base, and redo is cleared. With no edits the draft is the new base.
    ///
    /// Keys: pages and folders of the draft that the phone does not have (the draft made them)
    /// keep the keys the draft gave them. Pages and folders of the new base match the old base
    /// as in [`Session::reread`].
    ///
    /// On `Err` (the reply does not decode) nothing changes, and the draft is kept.
    pub fn reread_keeping_edits(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
        lib: &Library,
    ) -> Result<(Vec<DecodeNote>, Vec<Conflict>), DecodeError> {
        let edits = diff(&self.base, self.history.layout());
        let notes = self.reread(reply, grid)?;
        let conflicts = match replay(&self.base, &edits, lib) {
            Ok(r) => {
                if !edits.is_empty() && r.layout != self.base {
                    self.history.push(r.layout);
                }
                r.conflicts
            }
            // The new base is view-only: it refuses every edit.
            Err(e) => edits
                .iter()
                .map(|c| Conflict {
                    change: c.clone(),
                    reason: ConflictReason::BaseRefused(e.clone()),
                })
                .collect(),
        };
        Ok((notes, conflicts))
    }

    /// Read the phone after the current draft was written to it. Pages and folders that match
    /// the draft without ambiguity keep their keys, so pages and folders the draft made keep
    /// theirs too. Call this only for the read that checks a write of this draft: for any other
    /// read the phone does not hold the draft, so use [`Session::reread`].
    ///
    /// The phone is the new base and the new draft, so undo and redo are cleared. On `Err`
    /// nothing changes.
    pub fn readback_after_apply(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
    ) -> Result<Vec<DecodeNote>, DecodeError> {
        let draft = self.history.layout();
        let (layout, notes) = self
            .keys
            .attempt(|keys| decode(reply, grid, Some(draft), keys))?;
        self.set_base(layout);
        Ok(notes)
    }

    fn set_base(&mut self, layout: Layout) {
        self.base = layout.clone();
        self.history = History::new(layout);
    }

    /// The draft: the base plus the edits.
    pub fn layout(&self) -> &Layout {
        self.history.layout()
    }

    /// The last layout read from the phone.
    pub fn base(&self) -> &Layout {
        &self.base
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Step back. Returns `false` when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        self.history.undo()
    }

    /// Step forward. Returns `false` when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        self.history.redo()
    }

    // Each edit below runs the `Layout` op of the same name on the current layout. On `Ok` the
    // result becomes current and the old layout goes on the undo stack. On `Err` nothing changes.

    pub fn move_item(&mut self, item: &ItemId, to: Place) -> Result<&Layout, EditError> {
        self.history.apply(|l| l.move_item(item, to))
    }

    pub fn move_to_new_page(&mut self, item: &ItemId, index: u8) -> Result<&Layout, EditError> {
        let keys = &mut self.keys;
        self.history
            .apply(|l| keys.attempt(|k| l.move_to_new_page(item, index, k)))
    }

    /// Returns the removed icon, as data for the caller.
    pub fn to_library(&mut self, item: &ItemId) -> Result<Icon, EditError> {
        self.history.apply_with(|l| l.to_library(item))
    }

    pub fn from_library(&mut self, icon: Icon, to: Place) -> Result<&Layout, EditError> {
        self.history.apply(|l| l.from_library(icon, to))
    }

    pub fn from_library_to_new_page(
        &mut self,
        icon: Icon,
        index: u8,
    ) -> Result<&Layout, EditError> {
        let keys = &mut self.keys;
        self.history
            .apply(|l| keys.attempt(|k| l.from_library_to_new_page(icon, index, k)))
    }

    pub fn create_folder(
        &mut self,
        dragged: &ItemId,
        onto: &ItemId,
        name: &str,
    ) -> Result<&Layout, EditError> {
        let keys = &mut self.keys;
        self.history
            .apply(|l| keys.attempt(|k| l.create_folder(dragged, onto, name, k)))
    }

    pub fn rename_folder(&mut self, key: FolderKey, name: &str) -> Result<&Layout, EditError> {
        self.history.apply(|l| l.rename_folder(key, name))
    }

    pub fn dissolve_folder(&mut self, key: FolderKey) -> Result<&Layout, EditError> {
        self.history.apply(|l| l.dissolve_folder(key))
    }

    pub fn pin(&mut self, item: &ItemId, cell: Cell) -> Result<&Layout, EditError> {
        self.history.apply(|l| l.pin(item, cell))
    }

    pub fn unpin(&mut self, item: &ItemId) -> Result<&Layout, EditError> {
        self.history.apply(|l| l.unpin(item))
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use bytes::Bytes;

    use super::*;
    use crate::decode::DecodeError;
    use crate::edit::EditError;
    use crate::id::{KeyKind, KeysExhausted};
    use crate::testkit::{id, name};

    fn app(n: u32) -> String {
        let s = name(n);
        format!(
            "<dict><key>bundleIdentifier</key><string>{s}</string>\
             <key>displayIdentifier</key><string>{s}</string></dict>"
        )
    }

    /// A reply with an empty dock and one page per entry, each a list of app numbers.
    fn reply(pages: &[&[u32]]) -> RawReply {
        let mut body = String::new();
        for p in pages {
            body.push_str("<array>");
            body.extend(p.iter().map(|n| app(*n)));
            body.push_str("</array>");
        }
        RawReply::parse(Bytes::from(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <plist version=\"1.0\"><array><array/>{body}</array></plist>"
        )))
        .unwrap()
    }

    /// A session on `pages` whose next key of each kind is the last one there is.
    fn nearly_exhausted(pages: &[&[u32]]) -> Session {
        let mut s = Session::read(&reply(pages), Arc::new(Grid::default()))
            .unwrap()
            .0;
        s.keys = KeyAlloc::starting_at(NonZeroU32::MAX);
        s
    }

    #[test]
    fn an_edit_past_the_last_page_key_fails_and_changes_nothing() {
        let mut s = nearly_exhausted(&[&[1, 2, 3]]);
        s.move_to_new_page(&id(1), 1).unwrap();
        assert_eq!(s.layout().pages()[1].key().get(), u32::MAX);
        let before = s.layout().clone();
        assert_eq!(
            s.move_to_new_page(&id(2), 2),
            Err(EditError::KeysExhausted(KeysExhausted(KeyKind::Page)))
        );
        let icon = s.to_library(&id(3)).unwrap();
        assert_eq!(
            s.from_library_to_new_page(icon, 0).unwrap_err(),
            EditError::KeysExhausted(KeysExhausted(KeyKind::Page))
        );
        assert!(s.undo());
        assert_eq!(s.layout(), &before);
    }

    #[test]
    fn an_edit_past_the_last_folder_key_fails_and_changes_nothing() {
        let mut s = nearly_exhausted(&[&[1, 2, 3, 4]]);
        s.create_folder(&id(1), &id(2), "One").unwrap();
        let before = s.layout().clone();
        assert_eq!(
            s.create_folder(&id(3), &id(4), "Two"),
            Err(EditError::KeysExhausted(KeysExhausted(KeyKind::Folder)))
        );
        assert_eq!(s.layout(), &before);
    }

    #[test]
    fn a_reread_past_the_last_page_key_fails_and_changes_nothing() {
        let mut s = nearly_exhausted(&[&[1, 2]]);
        // Two new pages need two fresh keys. Only one is left.
        let e = s.reread(&reply(&[&[1, 2], &[3], &[4]]), Arc::new(Grid::default()));
        assert_eq!(
            e,
            Err(DecodeError::KeysExhausted(KeysExhausted(KeyKind::Page)))
        );
        assert_eq!(s.layout().pages().len(), 1);
        assert_eq!(s.base().pages().len(), 1);
        // The failed read handed out no key: the last one is still there for an edit.
        s.move_to_new_page(&id(2), 1).unwrap();
        assert_eq!(s.layout().pages()[1].key().get(), u32::MAX);
    }

    #[test]
    fn readback_after_apply_keeps_the_keys_of_pages_the_draft_made() {
        let mut s = Session::read(&reply(&[&[1, 2], &[3, 4]]), Arc::new(Grid::default()))
            .unwrap()
            .0;
        s.move_to_new_page(&id(1), 2).unwrap();
        let draft: Vec<_> = s.layout().pages().iter().map(|p| p.key()).collect();
        s.readback_after_apply(&reply(&[&[2], &[3, 4], &[1]]), Arc::new(Grid::default()))
            .unwrap();
        let read: Vec<_> = s.layout().pages().iter().map(|p| p.key()).collect();
        assert_eq!(read, draft);
        assert_eq!(s.base(), s.layout());
        assert!(!s.can_undo());
    }

    // ---- reread_keeping_edits ------------------------------------------------------------

    fn tile_ids(l: &crate::layout::Layout, page: usize) -> Vec<crate::id::ItemId> {
        l.pages()[page]
            .tiles()
            .iter()
            .map(crate::item::Tile::id)
            .collect()
    }

    fn read(pages: &[&[u32]]) -> Session {
        Session::read(&reply(pages), Arc::new(Grid::default()))
            .unwrap()
            .0
    }

    #[test]
    fn the_edits_move_onto_the_new_base() {
        let mut s = read(&[&[1, 2, 3], &[4, 5]]);
        let p2 = s.layout().pages()[1].key();
        s.move_item(
            &id(1),
            Place {
                container: crate::edit::Container::Page(p2),
                index: 0,
            },
        )
        .unwrap();
        s.move_to_new_page(&id(5), 2).unwrap();
        // The phone got app 9 on page 1 meanwhile.
        let (_, conflicts) = s
            .reread_keeping_edits(
                &reply(&[&[9, 1, 2, 3], &[4, 5]]),
                Arc::new(Grid::default()),
                &Library::new(),
            )
            .unwrap();
        assert_eq!(conflicts, vec![]);
        // The phone's page 1 keeps app 9, and the edits are on top of it.
        assert_eq!(tile_ids(s.layout(), 0), [id(9), id(2), id(3)]);
        assert_eq!(tile_ids(s.layout(), 1), [id(1), id(4)]);
        assert_eq!(tile_ids(s.layout(), 2), [id(5)]);
        // The base is what the phone sent, and one undo gets back to it.
        assert_eq!(tile_ids(s.base(), 0), [id(9), id(1), id(2), id(3)]);
        assert!(s.can_undo());
        assert!(s.undo());
        assert_eq!(s.layout(), s.base());
        assert!(!s.can_undo());
    }

    #[test]
    fn an_edit_that_no_longer_applies_is_reported_and_the_rest_is_kept() {
        let mut s = read(&[&[1, 2, 3], &[4, 5]]);
        let p2 = s.layout().pages()[1].key();
        let to_p2 = |index| Place {
            container: crate::edit::Container::Page(p2),
            index,
        };
        s.move_item(&id(3), to_p2(0)).unwrap();
        s.move_item(&id(1), to_p2(0)).unwrap();
        // The phone lost app 3.
        let (_, conflicts) = s
            .reread_keeping_edits(
                &reply(&[&[1, 2], &[4, 5]]),
                Arc::new(Grid::default()),
                &Library::new(),
            )
            .unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].reason, ConflictReason::ItemMissing);
        assert_eq!(tile_ids(s.layout(), 0), [id(2)]);
        assert_eq!(tile_ids(s.layout(), 1), [id(1), id(4), id(5)]);
    }

    #[test]
    fn pages_and_folders_the_draft_made_keep_their_keys() {
        let mut s = read(&[&[1, 2, 3, 4]]);
        s.create_folder(&id(1), &id(2), "Mine").unwrap();
        s.move_to_new_page(&id(4), 1).unwrap();
        let draft_page = s.layout().pages()[1].key();
        let draft_folder = match &s.layout().pages()[0].tiles()[0] {
            crate::item::Tile::Folder(f) => f.key(),
            other => panic!("{other:?}"),
        };
        let (_, conflicts) = s
            .reread_keeping_edits(
                &reply(&[&[1, 2, 3, 4]]),
                Arc::new(Grid::default()),
                &Library::new(),
            )
            .unwrap();
        assert_eq!(conflicts, vec![]);
        assert_eq!(s.layout().pages().len(), 2);
        assert_eq!(s.layout().pages()[1].key(), draft_page);
        assert!(matches!(
            &s.layout().pages()[0].tiles()[0],
            crate::item::Tile::Folder(f) if f.key() == draft_folder
        ));
        // A key the draft made is not handed out again.
        let base_keys: Vec<_> = s.base().pages().iter().map(|p| p.key()).collect();
        assert!(!base_keys.contains(&draft_page));
    }

    #[test]
    fn an_app_that_came_from_the_library_comes_back_from_the_caller() {
        let mut s = read(&[&[1, 2, 3]]);
        let icon = s.to_library(&id(3)).unwrap();
        let p1 = s.layout().pages()[0].key();
        s.from_library(
            icon.clone(),
            Place {
                container: crate::edit::Container::Page(p1),
                index: 0,
            },
        )
        .unwrap();
        s.to_library(&id(2)).unwrap();
        // The phone has app 2 and 3 on screen as before. App 3 is on screen already.
        let mut lib = Library::new();
        lib.insert_icon(icon);
        let (_, conflicts) = s
            .reread_keeping_edits(&reply(&[&[1, 2, 3]]), Arc::new(Grid::default()), &lib)
            .unwrap();
        // `to_library(3)` then `from_library(3)` leaves app 3 on screen, moved to the front.
        assert_eq!(conflicts, vec![]);
        assert_eq!(tile_ids(s.layout(), 0), [id(3), id(1)]);
    }

    /// Items on screen that were read with display id `n`, under any id.
    fn copies_of(l: &crate::layout::Layout, n: u32) -> usize {
        let want = name(n);
        l.pages()
            .iter()
            .flat_map(|p| p.tiles())
            .filter(|t| matches!(t, crate::item::Tile::Icon(i) if i.raw().get_str("displayIdentifier") == Some(want.as_str())))
            .count()
    }

    #[test]
    fn an_app_the_phone_shows_twice_is_not_brought_in_or_sent_away() {
        let mut s = read(&[&[1, 2], &[4]]);
        let p1 = s.layout().pages()[0].key();
        let icon = crate::testkit::app(3);
        s.from_library(
            icon.clone(),
            Place {
                container: crate::edit::Container::Page(p1),
                index: 1,
            },
        )
        .unwrap();
        s.to_library(&id(4)).unwrap();
        let mut lib = Library::new();
        lib.insert_icon(icon);
        // The phone shows app 3 twice and app 4 twice. Decode gives each copy an anonymous id.
        let (_, conflicts) = s
            .reread_keeping_edits(
                &reply(&[&[1, 2, 3, 3], &[4, 4]]),
                Arc::new(Grid::default()),
                &lib,
            )
            .unwrap();
        let reasons: Vec<_> = conflicts.iter().map(|c| c.reason.clone()).collect();
        assert_eq!(
            reasons,
            vec![
                ConflictReason::Duplicated { copies: 2 },
                ConflictReason::Duplicated { copies: 2 }
            ]
        );
        assert_eq!(copies_of(s.layout(), 3), 2);
        assert_eq!(copies_of(s.layout(), 4), 2);
        assert_eq!(s.layout(), s.base());
    }

    #[test]
    fn a_view_only_base_refuses_every_edit() {
        let mut s = read(&[&[1, 2], &[3]]);
        let p2 = s.layout().pages()[1].key();
        s.move_item(
            &id(1),
            Place {
                container: crate::edit::Container::Page(p2),
                index: 0,
            },
        )
        .unwrap();
        // 16 pages: over the page limit, so the layout is view-only.
        let many: Vec<Vec<u32>> = (1..=16).map(|n| vec![n]).collect();
        let many: Vec<&[u32]> = many.iter().map(Vec::as_slice).collect();
        let (_, conflicts) = s
            .reread_keeping_edits(&reply(&many), Arc::new(Grid::default()), &Library::new())
            .unwrap();
        assert_eq!(conflicts.len(), 1);
        assert!(matches!(
            conflicts[0].reason,
            ConflictReason::BaseRefused(EditError::ReadOnly(_))
        ));
        assert_eq!(s.layout(), s.base());
    }

    #[test]
    fn a_reply_that_does_not_decode_keeps_the_draft() {
        let mut s = read(&[&[1, 2, 3]]);
        s.move_to_new_page(&id(1), 1).unwrap();
        let draft = s.layout().clone();
        let bad = RawReply::parse(Bytes::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>error</key><string>InvalidService</string></dict></plist>",
        ))
        .unwrap();
        assert!(
            s.reread_keeping_edits(&bad, Arc::new(Grid::default()), &Library::new())
                .is_err()
        );
        assert_eq!(s.layout(), &draft);
        assert!(s.can_undo());
    }

    #[test]
    fn no_edits_make_the_draft_the_new_base() {
        let mut s = read(&[&[1, 2, 3]]);
        let (_, conflicts) = s
            .reread_keeping_edits(
                &reply(&[&[1, 2, 3, 4]]),
                Arc::new(Grid::default()),
                &Library::new(),
            )
            .unwrap();
        assert_eq!(conflicts, vec![]);
        assert_eq!(s.layout(), s.base());
        assert!(!s.can_undo());
    }
}
