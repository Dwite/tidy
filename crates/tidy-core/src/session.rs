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
//! move every note to the other page. Only [`Session::readback_after_apply`] takes keys from the
//! draft, and only with the [`TargetHeld`] proof that [`compare`](crate::compare()) gives for a
//! read that holds the draft.

use std::sync::Arc;

use crate::canon::{canon, fingerprint};
use crate::compare::TargetHeld;
use crate::decode::{DecodeError, DecodeNote, Prev, decode};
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
        let (layout, notes) = decode(reply, grid, Prev::None, &mut keys)?;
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
    /// The phone is the new base and the new draft, so the edits, undo and redo are dropped.
    /// On `Err` nothing changes.
    pub fn reread(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
    ) -> Result<Vec<DecodeNote>, DecodeError> {
        let (layout, notes) = decode(reply, grid, Prev::Matched(&self.base), &mut self.keys)?;
        self.set_base(layout);
        Ok(notes)
    }

    /// Take the read that [`compare`](crate::compare()) matched against the current draft.
    /// `held` comes from that [`Verdict::Match`](crate::Verdict::Match). Every page and folder
    /// keeps the key of the draft page or folder it matched, even when a tolerance (a stray web
    /// clip, say) changed its members, so pages and folders the draft made keep theirs too.
    ///
    /// For any read without a `Match`, the phone may not hold the draft: use
    /// [`Session::reread`]. The phone is the new base and the new draft, so undo and redo are
    /// cleared. On `Err` nothing changes. [`DecodeError::NotVerified`]: `reply` is not the
    /// read `held` is for, or the draft changed since.
    pub fn readback_after_apply(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
        held: &TargetHeld,
    ) -> Result<Vec<DecodeNote>, DecodeError> {
        let draft = self.history.layout();
        if fingerprint(&canon(draft)) != held.target() {
            return Err(DecodeError::NotVerified);
        }
        let (layout, notes) = decode(reply, grid, Prev::Held(draft), &mut self.keys)?;
        if fingerprint(&canon(&layout)) != held.read() {
            return Err(DecodeError::NotVerified);
        }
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
            .apply(|l| l.move_to_new_page(item, index, keys))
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
            .apply(|l| l.from_library_to_new_page(icon, index, keys))
    }

    pub fn create_folder(
        &mut self,
        dragged: &ItemId,
        onto: &ItemId,
        name: &str,
    ) -> Result<&Layout, EditError> {
        let keys = &mut self.keys;
        self.history
            .apply(|l| l.create_folder(dragged, onto, name, keys))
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
    use crate::compare::{ReadbackPolicy, WriteFacts, compare};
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
    }

    #[test]
    fn readback_after_apply_keeps_the_keys_of_pages_the_draft_made() {
        let mut s = Session::read(&reply(&[&[1, 2], &[3, 4]]), Arc::new(Grid::default()))
            .unwrap()
            .0;
        s.move_to_new_page(&id(1), 2).unwrap();
        let draft: Vec<_> = s.layout().pages().iter().map(|p| p.key()).collect();
        let r = reply(&[&[2], &[3, 4], &[1]]);
        let read = Session::read(&r, Arc::new(Grid::default())).unwrap().0;
        let v = compare(
            read.layout(),
            s.layout(),
            s.base(),
            &WriteFacts::default(),
            &ReadbackPolicy::default(),
        );
        s.readback_after_apply(&r, Arc::new(Grid::default()), v.held().unwrap())
            .unwrap();
        let read: Vec<_> = s.layout().pages().iter().map(|p| p.key()).collect();
        assert_eq!(read, draft);
        assert_eq!(s.base(), s.layout());
        assert!(!s.can_undo());
    }
}
