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
//! draft, and only with the [`TargetHeld`] proof that [`Session::compare_readback`] gives for the
//! exact reply it matched against this draft.
//!
//! A read changes nothing until it succeeds: decode runs on a copy of the key allocator, and the
//! session keeps the copy only on `Ok`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::compare::{Mismatch, ReadbackPolicy, Site, TargetHeld, Verdict, WriteFacts, compare};
use crate::decode::{DecodeError, DecodeNote, Prev, decode, error_envelope};
use crate::edit::{EditError, Place};
use crate::history::History;
use crate::id::{Cell, FolderKey, ItemId, KeyAlloc};
use crate::item::Icon;
use crate::layout::{Grid, Layout};
use crate::raw::RawReply;

/// The layout of one phone while it is edited. See the module docs.
#[derive(Debug)]
pub struct Session {
    /// Unique in the process. A proof of another session never fits this one.
    id: u64,
    /// Goes up by one on every change of the draft or the base, and never goes down. A proof
    /// fits only the revision it was made for.
    revision: u64,
    keys: KeyAlloc,
    /// The last layout read from the phone. Re-reads match keys against it.
    base: Layout,
    /// The reply `base` was decoded from. A write sends locked pages back out of it (G3), so the
    /// two are only ever set together.
    base_reply: RawReply,
    /// The draft: `base` plus the edits, with undo and redo.
    history: History,
}

impl Session {
    /// Start a session from the first read of a phone. The layout is the base and the draft.
    pub fn read(reply: &RawReply, grid: Arc<Grid>) -> Result<(Self, Vec<DecodeNote>), DecodeError> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let mut keys = KeyAlloc::new();
        let (layout, notes) = decode(reply, grid, Prev::None, &mut keys)?;
        Ok((
            Self {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                revision: 0,
                keys,
                base: layout.clone(),
                base_reply: reply.clone(),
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
        let mut keys = self.keys.clone();
        let (layout, notes) = decode(reply, grid, Prev::Matched(&self.base), &mut keys)?;
        self.keys = keys;
        self.set_base(reply, layout);
        Ok(notes)
    }

    /// Compare the read a write left on the phone with the draft, the target of that write.
    /// `before` is the reply read before the write. See [`compare`] for the verdicts.
    ///
    /// A [`Verdict::Match`] carries the [`TargetHeld`] proof for
    /// [`Session::readback_after_apply`]. It binds this reply's bytes, `grid`, this session and
    /// the draft's current revision. Nothing in the session changes. An error envelope from
    /// SpringBoard is `Err` (G4).
    ///
    /// The draft was laid out on its own grid. A `grid` that is not equal to it cannot prove
    /// the draft: the verdict is a [`Verdict::Mismatch`] at [`Site::Grid`].
    pub fn compare_readback(
        &self,
        reply: &RawReply,
        grid: Arc<Grid>,
        before: &RawReply,
        used: &WriteFacts,
        p: &ReadbackPolicy,
    ) -> Result<Verdict, DecodeError> {
        if let Some(msg) = error_envelope(reply) {
            return Err(DecodeError::DeviceSaid(msg));
        }
        if *grid != **self.layout().grid() {
            return Ok(Verdict::Mismatch(vec![Mismatch {
                at: Site::Grid,
                expected: Vec::new(),
                actual: Vec::new(),
                hint: None,
            }]));
        }
        Ok(match compare(reply, self.layout(), before, used, p) {
            Verdict::Match {
                tolerated,
                unverified,
                ..
            } => Verdict::Match {
                tolerated,
                unverified,
                held: Some(TargetHeld::new(reply, grid, self.id, self.revision)),
            },
            other => other,
        })
    }

    /// Take the read that [`Session::compare_readback`] matched against the current draft.
    /// `held` comes from that [`Verdict::Match`]. Every page and folder keeps the key of the
    /// draft page or folder it matched, even when a tolerance (a stray web clip, say) changed
    /// its members, so pages and folders the draft made keep theirs too.
    ///
    /// For any read without a `Match`, the phone may not hold the draft: use
    /// [`Session::reread`]. The phone is the new base and the new draft, so undo and redo are
    /// cleared. On `Err` nothing changes, the key allocator included.
    /// [`DecodeError::NotVerified`]: `held` is not for this reply, this grid, this session or
    /// this draft revision. Any edit, undo, redo or read since the match changes the revision.
    pub fn readback_after_apply(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
        held: &TargetHeld,
    ) -> Result<Vec<DecodeNote>, DecodeError> {
        if !held.is_for(reply, &grid, self.id, self.revision) {
            return Err(DecodeError::NotVerified);
        }
        let mut keys = self.keys.clone();
        let (layout, notes) = decode(reply, grid, Prev::Held(self.layout()), &mut keys)?;
        self.keys = keys;
        self.set_base(reply, layout);
        Ok(notes)
    }

    fn set_base(&mut self, reply: &RawReply, layout: Layout) {
        self.base = layout.clone();
        self.base_reply = reply.clone();
        self.history = History::new(layout);
        self.revision += 1;
    }

    /// Count a change of the draft when `changed`, and pass `out` through.
    fn bump<T>(revision: &mut u64, changed: bool, out: T) -> T {
        if changed {
            *revision += 1;
        }
        out
    }

    /// The draft: the base plus the edits.
    pub fn layout(&self) -> &Layout {
        self.history.layout()
    }

    /// The last layout read from the phone.
    pub fn base(&self) -> &Layout {
        &self.base
    }

    /// The reply [`Session::base`] was decoded from.
    pub fn base_reply(&self) -> &RawReply {
        &self.base_reply
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Step back. Returns `false` when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        let done = self.history.undo();
        Self::bump(&mut self.revision, done, done)
    }

    /// Step forward. Returns `false` when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        let done = self.history.redo();
        Self::bump(&mut self.revision, done, done)
    }

    /// Run `f` on the draft. On `Ok` the result becomes the draft and the old one goes on the
    /// undo stack. On `Err` nothing changes.
    fn edit(
        &mut self,
        f: impl FnOnce(&Layout, &mut KeyAlloc) -> Result<Layout, EditError>,
    ) -> Result<&Layout, EditError> {
        let keys = &mut self.keys;
        let out = self.history.apply(|l| f(l, keys));
        Self::bump(&mut self.revision, out.is_ok(), out)
    }

    // Each edit below runs the `Layout` op of the same name through `edit`.

    pub fn move_item(&mut self, item: &ItemId, to: Place) -> Result<&Layout, EditError> {
        self.edit(|l, _| l.move_item(item, to))
    }

    pub fn move_to_new_page(&mut self, item: &ItemId, index: u8) -> Result<&Layout, EditError> {
        self.edit(|l, keys| l.move_to_new_page(item, index, keys))
    }

    /// Returns the removed icon, as data for the caller.
    pub fn to_library(&mut self, item: &ItemId) -> Result<Icon, EditError> {
        let out = self.history.apply_with(|l| l.to_library(item));
        Self::bump(&mut self.revision, out.is_ok(), out)
    }

    pub fn from_library(&mut self, icon: Icon, to: Place) -> Result<&Layout, EditError> {
        self.edit(|l, _| l.from_library(icon, to))
    }

    pub fn from_library_to_new_page(
        &mut self,
        icon: Icon,
        index: u8,
    ) -> Result<&Layout, EditError> {
        self.edit(|l, keys| l.from_library_to_new_page(icon, index, keys))
    }

    pub fn create_folder(
        &mut self,
        dragged: &ItemId,
        onto: &ItemId,
        name: &str,
    ) -> Result<&Layout, EditError> {
        self.edit(|l, keys| l.create_folder(dragged, onto, name, keys))
    }

    pub fn rename_folder(&mut self, key: FolderKey, name: &str) -> Result<&Layout, EditError> {
        self.edit(|l, _| l.rename_folder(key, name))
    }

    pub fn dissolve_folder(&mut self, key: FolderKey) -> Result<&Layout, EditError> {
        self.edit(|l, _| l.dissolve_folder(key))
    }

    pub fn pin(&mut self, item: &ItemId, cell: Cell) -> Result<&Layout, EditError> {
        self.edit(|l, _| l.pin(item, cell))
    }

    pub fn unpin(&mut self, item: &ItemId) -> Result<&Layout, EditError> {
        self.edit(|l, _| l.unpin(item))
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;
    use crate::compare::{ReadbackPolicy, WriteFacts};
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
        RawReply::parse(crate::raw::xml_body_to_binary(&format!(
            "<array><array/>{body}</array>"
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
        let v = s
            .compare_readback(
                &r,
                Arc::new(Grid::default()),
                &reply(&[&[1, 2], &[3, 4]]),
                &WriteFacts::default(),
                &ReadbackPolicy::default(),
            )
            .unwrap();
        s.readback_after_apply(&r, Arc::new(Grid::default()), v.held().unwrap())
            .unwrap();
        let read: Vec<_> = s.layout().pages().iter().map(|p| p.key()).collect();
        assert_eq!(read, draft);
        assert_eq!(s.base(), s.layout());
        assert!(!s.can_undo());
    }
}
