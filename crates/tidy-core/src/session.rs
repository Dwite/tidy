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
//! A proof is for the last look at the phone. Every reply the session is handed (a read, a
//! re-read, a readback compare or a readback taken after an apply) is a new look, whatever comes
//! of it, so a proof made before it never fits after it ([`Session::observe`]). So is every
//! answer the phone gives the device, handed in or not: the session shares the device's
//! [`Looks`], judges only the reply of the last one, and takes a proof only while its look is
//! still the last. Judging a reply outside a session is not possible: the comparator is
//! crate-private.
//!
//! A read changes no layout until it succeeds: decode runs on a copy of the key allocator, and
//! the session keeps the copy only on `Ok`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::change::{Conflict, ConflictReason, Lost, Replayed, diff, refused, replay};
use crate::compare::{
    Mismatch, ReadbackPolicy, Site, TargetHeld, Unverifiable, Verdict, WriteFacts, compare,
};
use crate::decode::{DecodeError, DecodeNote, Prev, decode, error_envelope};
use crate::edit::{EditError, Place};
use crate::history::History;
use crate::id::{Cell, FolderKey, ItemId, KeyAlloc};
use crate::item::Icon;
use crate::layout::{Grid, Layout};
use crate::looks::{Looks, digest};
use crate::raw::{ContentDigest, RawReply, content_digest};
use crate::target::target_tree;

/// The reply and grid a base was decoded from, and the notes of that decode. A write sends
/// locked pages back out of the reply (G3), so it is only ever set with the base.
#[derive(Debug)]
struct Source {
    reply: RawReply,
    grid: Arc<Grid>,
    notes: Vec<DecodeNote>,
}

impl Source {
    fn new(reply: &RawReply, grid: Arc<Grid>, notes: &[DecodeNote]) -> Self {
        Self {
            reply: reply.clone(),
            grid,
            notes: notes.to_vec(),
        }
    }
}

/// What [`Session::reread_keeping_edits`] did with the draft over a new read.
#[derive(Debug)]
pub struct Rebased {
    /// The notes of the decode.
    pub notes: Vec<DecodeNote>,
    /// The edits the new draft does not keep.
    pub conflicts: Vec<Conflict>,
    /// Undo steps that could not stay apart over the new read: each joined the step after it.
    pub folded: usize,
}

/// The layout of one phone while it is edited. See the module docs.
#[derive(Debug)]
pub struct Session {
    /// Unique in the process. A proof of another session never fits this one.
    id: u64,
    /// Goes up by one on every change of the draft and on every look at the phone, and never goes
    /// down. A proof fits only the revision it was made for.
    revision: u64,
    keys: KeyAlloc,
    /// The last layout read from the phone. Re-reads match keys against it.
    base: Layout,
    /// What `base` was decoded from.
    source: Source,
    /// The draft: `base` plus the edits, with undo and redo.
    history: History,
    /// Every answer of the phone, shared with its device.
    looks: Looks,
}

impl Session {
    /// Start a session from the first read of a phone. The layout is the base and the draft.
    /// `looks` is the phone's record of answers, from its [`Device`](crate::Device): the session
    /// keeps it for every readback.
    pub fn read(
        reply: &RawReply,
        grid: Arc<Grid>,
        looks: &Looks,
    ) -> Result<(Self, Vec<DecodeNote>), DecodeError> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let mut keys = KeyAlloc::new();
        let (layout, notes) = decode(reply, grid.clone(), Prev::None, &mut keys)?;
        Ok((
            Self {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                revision: 0,
                keys,
                base: layout.clone(),
                source: Source::new(reply, grid, &notes),
                history: History::new(layout),
                looks: looks.clone(),
            },
            notes,
        ))
    }

    /// Read the same phone again, with no write since the last read. Pages and folders that
    /// match the base without ambiguity keep their keys (G5). Others get keys this session never
    /// handed out. The draft does not take part: edits not yet written are not on the phone.
    ///
    /// The phone is the new base and the new draft, so the edits, undo and redo are dropped. To
    /// keep the edits, use [`Session::reread_keeping_edits`]. On `Err` the layouts, the history
    /// and the keys do not change. The reply is a look at the phone all the same, so a proof
    /// made before it no longer fits.
    pub fn reread(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
    ) -> Result<Vec<DecodeNote>, DecodeError> {
        self.observe();
        self.decode_base(reply, grid)
    }

    /// Decode `reply` as the new base, keys matched against the old base. On `Ok` it is the new
    /// draft too, with no undo or redo.
    fn decode_base(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
    ) -> Result<Vec<DecodeNote>, DecodeError> {
        let base = &self.base;
        let (layout, notes) = self
            .keys
            .attempt(|keys| decode(reply, grid.clone(), Prev::Matched(base), keys))?;
        self.land_read(layout, Source::new(reply, grid, &notes));
        Ok(notes)
    }

    /// Read the phone again and keep the user's edits. This is [`Session::reread`] for an app
    /// that holds a draft the user does not want to lose.
    ///
    /// The phone is the new base. The new draft is [`replay`] of the old base, the draft and the
    /// new read: each part of the layout (the dock, a page, a folder, the page list) comes from
    /// the draft when only the user changed it, and from the phone otherwise. The edits that touch
    /// a part the phone changed too are not kept, and come back as conflicts for the app to show
    /// (see [`ConflictReason`]). When the rest does not merge safely without them, no edit is kept
    /// and every edit is a conflict. Nothing is guessed.
    ///
    /// Each undo step of the draft is replayed onto the new read the same way, oldest first, and
    /// stays its own step when its replay drops no edit the draft's own replay keeps and keeps
    /// none it drops. A step that cannot be kept apart joins the next one, and
    /// [`Rebased::folded`] counts it, so the app can name it. Undo walks the kept steps back to
    /// the new base, and redo is cleared. With no edits the draft is the new base.
    ///
    /// Keys: pages and folders of the draft that the phone does not have (the draft made them)
    /// keep the keys the draft gave them. Pages and folders of the new base match the old base
    /// as in [`Session::reread`].
    ///
    /// A reply with the same bytes as the base's, read with the same grid, is the base: the base,
    /// the draft and the history stay, and the notes are the base's. A decode of it could give
    /// two pages with the same raw items new keys, and that would look like a phone change.
    ///
    /// On `Err` (the reply does not decode) the layouts, the history and the keys do not change,
    /// and the draft is kept. Whatever the outcome, the reply is a look at the phone, so a proof
    /// made before it no longer fits.
    pub fn reread_keeping_edits(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
    ) -> Result<Rebased, DecodeError> {
        self.observe();
        if reply.bytes() == self.source.reply.bytes() && *grid == *self.source.grid {
            return Ok(Rebased {
                notes: self.source.notes.clone(),
                conflicts: Vec::new(),
                folded: 0,
            });
        }
        let old = self.base.clone();
        let steps = self.history.steps().to_vec();
        let draft = self.history.layout().clone();
        let notes = self.decode_base(reply, grid)?;
        let (conflicts, folded) = match replay(&old, &draft, &self.base) {
            Ok(last) => {
                let folded = if last.layout == self.base {
                    0
                } else {
                    self.revision += 1;
                    self.replay_steps(&old, &steps, &last)
                };
                (last.conflicts, folded)
            }
            // A view-only layout takes no edit: the new base, or an old base with no edits.
            Err(e) => (
                refused(&old, &draft, &self.base, &ConflictReason::Refused(e)),
                0,
            ),
        };
        Ok(Rebased {
            notes,
            conflicts,
            folded,
        })
    }

    /// Push each of `steps` (the undo entries of a draft on `old`, oldest first) replayed onto
    /// the new base, then `last`, the draft's own replay. A step stays only when its replay drops
    /// just edits `last` drops too, and keeps none `last` drops: undo then never shows an edit
    /// the draft lost, nor loses one it kept. Returns how many steps joined the next one.
    fn replay_steps(&mut self, old: &Layout, steps: &[Layout], last: &Replayed) -> usize {
        let mut folded = 0;
        for step in steps {
            let Ok(r) = replay(old, step, &self.base) else {
                folded += 1;
                continue;
            };
            if &r.layout == self.history.layout() {
                continue;
            }
            let edits = diff(old, step);
            let fits = r.conflicts.iter().all(|c| last.conflicts.contains(c))
                && last.conflicts.iter().all(|c| {
                    r.conflicts.contains(c)
                        || !matches!(&c.lost, Lost::Change(ch) if edits.changes().contains(ch))
                });
            if fits {
                self.history.push(r.layout);
            } else {
                folded += 1;
            }
        }
        if &last.layout != self.history.layout() {
            self.history.push(last.layout.clone());
        }
        folded
    }

    /// Compare the read a write left on the phone with the draft, the target of that write.
    /// `before` is the reply read before the write. See [`compare`](crate::compare) for the
    /// verdicts. This is the only way to judge a reply against a draft.
    ///
    /// A [`Verdict::Match`] carries the [`TargetHeld`] proof for
    /// [`Session::readback_after_apply`]. It binds this reply's bytes, `grid`, this session,
    /// the revision of this look at the phone, and the reply's look in [`Looks`]. The layouts
    /// and the history do not change, but the compare is a look at the phone whatever its
    /// verdict, so a proof made before it no longer fits: only the proof of the last compare can
    /// apply. An error envelope from SpringBoard is `Err` (G4).
    ///
    /// [`DecodeError::NotTheLastLook`]: `reply` is not the last answer of the phone in
    /// [`Looks`]. The phone answered since, so the reply may not be what it holds.
    ///
    /// The draft was laid out on its own grid. A `grid` that is not equal to it cannot prove
    /// the draft: the verdict is a [`Verdict::Mismatch`] at [`Site::Grid`].
    pub fn compare_readback(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
        before: &RawReply,
        used: &WriteFacts,
        p: &ReadbackPolicy,
    ) -> Result<Verdict, DecodeError> {
        self.observe();
        if let Some(msg) = error_envelope(reply) {
            return Err(DecodeError::DeviceSaid(msg));
        }
        let bytes = digest(reply);
        let Some(look) = self.looks.last_is(&bytes) else {
            return Err(DecodeError::NotTheLastLook);
        };
        if *grid != **self.layout().grid() {
            return Ok(Verdict::Mismatch(vec![Mismatch {
                at: Site::Grid,
                expected: Vec::new(),
                actual: Vec::new(),
                hint: None,
            }]));
        }
        let held = TargetHeld::new(bytes, grid, self.id, self.revision, look);
        Ok(compare(reply, self.layout(), before, used, *p, &held))
    }

    /// The [`ContentDigest`] of the tree a write of the draft must leave on the phone: a reply
    /// with this digest is an exact [`Verdict::Match`] of [`Session::compare_readback`] with
    /// these `used` facts, no tolerance. The apply journal keeps it, so recovery after a crash
    /// can tell the target from a phone that only shares its canonical form. It keeps the
    /// draft's grid beside it ([`Grid::digest`]): a reply on another grid is no match.
    pub fn expected_content(&self, used: &WriteFacts) -> ContentDigest {
        content_digest(&target_tree(self.layout(), used))
    }

    /// What no read can check about the draft as a write target (spec §8.4): the list a
    /// [`Verdict::Match`] of it carries. A plan and its journal intent keep it, so a success
    /// lists it whether the readback or crash recovery found it.
    pub fn target_limits(&self) -> Vec<Unverifiable> {
        crate::compare::unverified(self.layout())
    }

    /// Take the read that [`Session::compare_readback`] matched against the current draft.
    /// `held` comes from that [`Verdict::Match`]. Every page and folder keeps the key of the
    /// draft page or folder it matched, even when a tolerance (a stray web clip, say) changed
    /// its members, so pages and folders the draft made keep theirs too.
    ///
    /// For any read without a `Match`, the phone may not hold the draft: use
    /// [`Session::reread`]. The phone is the new base and the new draft, so undo and redo are
    /// cleared. On `Err` the layouts, the history and the key allocator do not change, but the
    /// proof is spent: the reply is a look at the phone.
    /// [`DecodeError::NotVerified`]: `held` is not for this reply, this grid, this session or
    /// this revision, or the phone answered since. Any edit, undo or redo, and any other look
    /// at the phone (a read or a compare, whatever its verdict) since the match changes the
    /// revision. Any answer of the phone the device recorded in [`Looks`] since the reply (a
    /// read, an error envelope, a transport error once a request went out) voids the proof.
    pub fn readback_after_apply(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
        held: &TargetHeld,
    ) -> Result<Vec<DecodeNote>, DecodeError> {
        let last = self.observe();
        let bytes = digest(reply);
        let look = self.looks.last_is(&bytes);
        if !held.is_for(&bytes, &grid, self.id, last, look) {
            return Err(DecodeError::NotVerified);
        }
        let draft = self.history.layout();
        let (layout, notes) = self
            .keys
            .attempt(|keys| decode(reply, grid.clone(), Prev::Held(draft), keys))?;
        self.land_read(layout, Source::new(reply, grid, &notes));
        Ok(notes)
    }

    /// A look at the phone. Every method handed a reply calls this first, whatever comes of the
    /// reply: a match, a mismatch, an error or a decode. The revision goes up, so a proof made
    /// before this look never fits after it. Returns the revision before this look: the one the
    /// proof of the last look was made for, if nothing changed since.
    fn observe(&mut self) -> u64 {
        let last = self.revision;
        self.revision += 1;
        last
    }

    /// A successful read: `layout` is the new base, and the new draft with no undo or redo.
    fn land_read(&mut self, layout: Layout, source: Source) {
        self.base = layout.clone();
        self.source = source;
        self.history = History::new(layout);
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
        &self.source.reply
    }

    /// What the last read of the phone showed: the base's reply and the grid it was read on.
    /// The state an approval of this session's draft is planned on.
    pub fn observed(&self) -> crate::journal::PhoneRead {
        crate::journal::PhoneRead::of(&self.source.reply, &self.source.grid)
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
    /// undo stack. On `Err` nothing changes, the key allocator included.
    fn edit(
        &mut self,
        f: impl FnOnce(&Layout, &mut KeyAlloc) -> Result<Layout, EditError>,
    ) -> Result<&Layout, EditError> {
        let keys = &mut self.keys;
        let out = self.history.apply(|l| keys.attempt(|k| f(l, k)));
        Self::bump(&mut self.revision, out.is_ok(), out)
    }

    // Each edit below runs the `Layout` op of the same name through `edit`.

    pub fn move_item(&mut self, item: &ItemId, to: Place) -> Result<&Layout, EditError> {
        self.edit(|l, _| l.move_item(item, to))
    }

    pub fn move_to_new_page(&mut self, item: &ItemId, index: usize) -> Result<&Layout, EditError> {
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
        index: usize,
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
        let mut s = Session::read(
            &reply(pages),
            Arc::new(Grid::default()),
            &crate::Looks::new(),
        )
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
        let mut s = Session::read(
            &reply(&[&[1, 2], &[3, 4]]),
            Arc::new(Grid::default()),
            &crate::Looks::new(),
        )
        .unwrap()
        .0;
        s.move_to_new_page(&id(1), 2).unwrap();
        let draft: Vec<_> = s.layout().pages().iter().map(|p| p.key()).collect();
        let r = reply(&[&[2], &[3, 4], &[1]]);
        s.looks.saw(&r);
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

    #[test]
    fn a_reread_with_the_base_bytes_voids_an_older_proof() {
        let mut s = read(&[&[1, 2, 3]]);
        s.move_to_new_page(&id(3), 1).unwrap();
        let two = reply(&[&[1, 2], &[3]]);
        s.looks.saw(&two);
        let v = s
            .compare_readback(
                &two,
                Arc::new(Grid::default()),
                &reply(&[&[1, 2, 3]]),
                &WriteFacts::default(),
                &ReadbackPolicy::default(),
            )
            .unwrap();
        let held = v.held().unwrap().clone();
        // The phone still has one page: the write did not land. Same bytes as the base.
        let conflicts = s
            .reread_keeping_edits(&reply(&[&[1, 2, 3]]), Arc::new(Grid::default()))
            .unwrap()
            .conflicts;
        assert_eq!(conflicts, vec![]);
        assert_eq!(s.layout().pages().len(), 2, "the draft is kept");
        assert!(s.can_undo(), "the history is kept");
        // The proof is older than that read.
        assert_eq!(
            s.readback_after_apply(&two, Arc::new(Grid::default()), &held),
            Err(DecodeError::NotVerified)
        );
        assert_eq!(s.base().pages().len(), 1);
    }

    // ---- raw entries: key order counts (PR 9 review, round 6) -----------------------------

    const XY: &str = "<key>x</key><integer>1</integer><key>y</key><integer>2</integer>";
    const YX: &str = "<key>y</key><integer>2</integer><key>x</key><integer>1</integer>";

    /// Page 1: apps 1 and 2. Page 2: folder `Work` with `iconLists = [[app 3], {malformed}]`.
    /// The malformed folder page is kept only in the page's raw entries, and locks the page.
    fn work_reply(malformed: &str) -> RawReply {
        RawReply::parse(crate::raw::xml_body_to_binary(&format!(
            "<array><array/><array>{}{}</array><array><dict>\
             <key>displayName</key><string>Work</string>\
             <key>listType</key><string>folder</string>\
             <key>iconLists</key><array><array>{}</array><dict>{malformed}</dict></array>\
             </dict></array></array>",
            app(1),
            app(2),
            app(3)
        )))
        .unwrap()
    }

    /// The keys of the malformed folder page in the tree a write of `l` sends.
    fn malformed_keys(l: &Layout) -> Vec<String> {
        let tree = crate::target::target_tree(l, &WriteFacts::default());
        let folder = tree.as_array().unwrap()[2].as_array().unwrap()[0]
            .as_dictionary()
            .unwrap();
        folder["iconLists"].as_array().unwrap()[1]
            .as_dictionary()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    }

    #[test]
    fn a_reread_writes_a_locked_page_in_the_key_order_the_phone_sent() {
        let mut s = Session::read(
            &work_reply(XY),
            Arc::new(Grid::default()),
            &crate::Looks::new(),
        )
        .unwrap()
        .0;
        assert!(s.layout().pages()[1].lock().is_some());
        let p1 = s.layout().pages()[0].key();
        s.move_item(&id(2), on_page(p1, 0)).unwrap();
        let conflicts = s
            .reread_keeping_edits(&work_reply(YX), Arc::new(Grid::default()))
            .unwrap()
            .conflicts;
        assert_eq!(conflicts, vec![]);
        assert_eq!(tile_ids(s.layout(), 0), [id(2), id(1)]);
        assert_eq!(malformed_keys(s.base()), ["y", "x"]);
        assert_eq!(malformed_keys(s.layout()), ["y", "x"]);
    }

    #[test]
    fn replay_sees_another_key_order_on_a_locked_page() {
        use crate::change::{Change, Conflict, Lost};
        use crate::layout::Page;
        let read = |r: &RawReply| {
            Session::read(r, Arc::new(Grid::default()), &crate::Looks::new())
                .unwrap()
                .0
                .layout()
                .clone()
        };
        let (base, other) = (read(&work_reply(XY)), read(&work_reply(YX)));
        let p2 = base.pages()[1].key();
        // The draft holds the raw entries of page 2 in the other key order.
        let mut pages = base.pages().to_vec();
        pages[1] = Arc::new(Page {
            exact: other.pages()[1].exact.clone(),
            ..(*pages[1]).clone()
        });
        let draft = Layout::from_decoded(
            base.grid().clone(),
            base.dock_arc().clone(),
            pages,
            None,
            None,
            None,
            base.form().clone(),
        );
        assert_ne!(draft, base);
        let r = replay(&base, &draft, &base).unwrap();
        // `diff` sees it too, so the conflict names the change.
        assert_eq!(
            r.conflicts,
            vec![Conflict {
                lost: Lost::Change(Change::PageEdited { key: p2, index: 1 }),
                reason: ConflictReason::Locked(p2),
            }]
        );
        assert_eq!(r.layout, base);
    }

    /// Review round 7, finding 2: a page with no modeled tile (one nested list) comes back with
    /// a nested dictionary in another key order. `diff` names it, as `replay` sees it.
    #[test]
    fn diff_sees_another_key_order_on_a_page_with_no_tile() {
        use crate::change::{Change, Conflict, Lost, diff};
        let nested = |d: &str| {
            RawReply::parse(crate::raw::xml_body_to_binary(&format!(
                "<array><array/><array>{}</array><array><array><dict>{d}</dict></array></array></array>",
                app(1)
            )))
            .unwrap()
        };
        let grid = || Arc::new(Grid::default());
        let (mut s, _) = Session::read(&nested(XY), grid(), &crate::Looks::new()).unwrap();
        let base = s.base().clone();
        assert_eq!(base.pages()[1].tiles(), []);
        s.reread(&nested(YX), grid()).unwrap();
        let p2 = base.pages()[1].key();
        assert_eq!(s.base().pages()[1].key(), p2);
        let edited = Change::PageEdited { key: p2, index: 1 };
        assert_eq!(
            diff(&base, s.base()).changes(),
            std::slice::from_ref(&edited)
        );
        // A draft that holds the other key order loses it to a phone that kept the first: the
        // conflict names the change, not the bare part.
        let r = replay(&base, s.base(), &base).unwrap();
        assert_eq!(
            r.conflicts,
            vec![Conflict {
                lost: Lost::Change(edited),
                reason: ConflictReason::Locked(p2),
            }]
        );
        assert_eq!(r.layout, base);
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
        Session::read(
            &reply(pages),
            Arc::new(Grid::default()),
            &crate::Looks::new(),
        )
        .unwrap()
        .0
    }

    fn on_page(p: crate::id::PageKey, index: usize) -> Place {
        Place {
            container: crate::edit::Container::Page(p),
            index,
        }
    }

    #[test]
    fn the_edits_move_onto_the_new_base() {
        let mut s = read(&[&[1, 2, 3], &[4, 5], &[6, 7]]);
        let p2 = s.layout().pages()[1].key();
        s.move_item(&id(1), on_page(p2, 0)).unwrap();
        s.move_to_new_page(&id(5), 2).unwrap();
        // The phone got app 9 on page 3 meanwhile.
        let conflicts = s
            .reread_keeping_edits(
                &reply(&[&[1, 2, 3], &[4, 5], &[9, 6, 7]]),
                Arc::new(Grid::default()),
            )
            .unwrap()
            .conflicts;
        assert_eq!(conflicts, vec![]);
        assert_eq!(tile_ids(s.layout(), 0), [id(2), id(3)]);
        assert_eq!(tile_ids(s.layout(), 1), [id(1), id(4)]);
        assert_eq!(tile_ids(s.layout(), 2), [id(5)]);
        assert_eq!(tile_ids(s.layout(), 3), [id(9), id(6), id(7)]);
        // The base is what the phone sent, and one undo per edit gets back to it.
        assert_eq!(tile_ids(s.base(), 2), [id(9), id(6), id(7)]);
        assert!(s.undo());
        assert_eq!(tile_ids(s.layout(), 1), [id(1), id(4), id(5)]);
        assert!(s.undo());
        assert_eq!(s.layout(), s.base());
        assert!(!s.can_undo());
    }

    /// P1-3 (r6): each edit stays its own undo step over a new read of the phone.
    #[test]
    fn each_edit_stays_its_own_undo_step() {
        let mut s = read(&[&[1, 2, 3], &[4, 5, 8], &[6, 7]]);
        let p3 = s.layout().pages()[2].key();
        s.move_item(&id(4), on_page(p3, 0)).unwrap();
        s.move_item(&id(5), on_page(p3, 0)).unwrap();
        // The phone swapped apps 1 and 2 meanwhile.
        s.reread_keeping_edits(
            &reply(&[&[2, 1, 3], &[4, 5, 8], &[6, 7]]),
            Arc::new(Grid::default()),
        )
        .unwrap();
        assert_eq!(tile_ids(s.layout(), 2), [id(5), id(4), id(6), id(7)]);
        assert!(s.undo());
        assert_eq!(tile_ids(s.layout(), 1), [id(5), id(8)]);
        assert_eq!(tile_ids(s.layout(), 2), [id(4), id(6), id(7)]);
        assert!(s.undo());
        assert_eq!(s.layout(), s.base());
        assert_eq!(tile_ids(s.layout(), 0), [id(2), id(1), id(3)]);
        assert!(!s.can_undo());
    }

    /// P1-3 (r6): a step whose replay would lose an edit the draft keeps cannot stay apart.
    /// It joins the next step, and the count names it.
    #[test]
    fn a_step_that_cannot_stay_apart_is_counted() {
        let mut s = read(&[&[1, 2, 3], &[4, 5], &[6, 7]]);
        let (p1, p2, p3) = (
            s.layout().pages()[0].key(),
            s.layout().pages()[1].key(),
            s.layout().pages()[2].key(),
        );
        s.move_item(&id(7), on_page(p3, 0)).unwrap();
        s.move_item(&id(1), on_page(p2, 0)).unwrap();
        s.move_item(&id(1), on_page(p1, 0)).unwrap();
        // The phone swapped apps 2 and 3. Over it, the middle step shows app 1 twice.
        let r = s
            .reread_keeping_edits(
                &reply(&[&[1, 3, 2], &[4, 5], &[6, 7]]),
                Arc::new(Grid::default()),
            )
            .unwrap();
        assert_eq!(r.conflicts, vec![]);
        assert_eq!(r.folded, 1);
        assert_eq!(tile_ids(s.layout(), 2), [id(7), id(6)]);
        assert!(s.undo());
        assert_eq!(s.layout(), s.base());
        assert!(!s.can_undo());
    }

    #[test]
    fn an_edit_of_a_page_the_phone_changed_is_reported_and_the_rest_is_kept() {
        let mut s = read(&[&[1, 2, 3], &[4, 5], &[6, 7]]);
        let (p1, p3) = (s.layout().pages()[0].key(), s.layout().pages()[2].key());
        s.move_item(&id(3), on_page(p1, 0)).unwrap();
        s.move_item(&id(7), on_page(p3, 0)).unwrap();
        // The phone got app 9 on page 1.
        let conflicts = s
            .reread_keeping_edits(
                &reply(&[&[1, 2, 3, 9], &[4, 5], &[6, 7]]),
                Arc::new(Grid::default()),
            )
            .unwrap()
            .conflicts;
        assert_eq!(conflicts.len(), 1);
        assert_eq!(
            conflicts[0].reason,
            ConflictReason::BothChanged(crate::change::Part::Page(p1))
        );
        assert_eq!(tile_ids(s.layout(), 0), [id(1), id(2), id(3), id(9)]);
        assert_eq!(tile_ids(s.layout(), 2), [id(7), id(6)]);
    }

    #[test]
    fn no_edit_is_kept_when_the_rest_needs_the_one_that_conflicts() {
        let mut s = read(&[&[1, 2, 3], &[4, 5]]);
        let p2 = s.layout().pages()[1].key();
        s.move_item(&id(3), on_page(p2, 0)).unwrap();
        s.move_item(&id(1), on_page(p2, 0)).unwrap();
        // The phone lost app 3. Page 2 alone would show app 1 twice.
        let conflicts = s
            .reread_keeping_edits(&reply(&[&[1, 2], &[4, 5]]), Arc::new(Grid::default()))
            .unwrap()
            .conflicts;
        assert_eq!(conflicts.len(), 2);
        assert_eq!(s.layout(), s.base());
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
        let conflicts = s
            .reread_keeping_edits(&reply(&[&[1, 2, 3, 4]]), Arc::new(Grid::default()))
            .unwrap()
            .conflicts;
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
    fn an_app_that_came_from_the_library_is_in_the_draft() {
        let mut s = read(&[&[1, 2, 3]]);
        let icon = s.to_library(&id(3)).unwrap();
        let p1 = s.layout().pages()[0].key();
        s.from_library(icon, on_page(p1, 0)).unwrap();
        s.to_library(&id(2)).unwrap();
        let conflicts = s
            .reread_keeping_edits(&reply(&[&[1, 2, 3]]), Arc::new(Grid::default()))
            .unwrap()
            .conflicts;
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
        s.from_library(crate::testkit::app(3), on_page(p1, 1))
            .unwrap();
        s.to_library(&id(4)).unwrap();
        // The phone shows app 3 twice and app 4 twice. Decode gives each copy an anonymous id.
        let conflicts = s
            .reread_keeping_edits(&reply(&[&[1, 2, 3, 3], &[4, 4]]), Arc::new(Grid::default()))
            .unwrap()
            .conflicts;
        assert_ne!(conflicts, vec![]);
        assert!(
            conflicts
                .iter()
                .all(|c| matches!(c.reason, ConflictReason::BothChanged(_))),
            "{conflicts:?}"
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
        let conflicts = s
            .reread_keeping_edits(&reply(&many), Arc::new(Grid::default()))
            .unwrap()
            .conflicts;
        assert_eq!(conflicts.len(), 1);
        assert!(matches!(
            conflicts[0].reason,
            ConflictReason::Refused(crate::change::ReplayRefused::Fresh(_))
        ));
        assert_eq!(s.layout(), s.base());
    }

    #[test]
    fn a_reply_that_does_not_decode_keeps_the_draft() {
        let mut s = read(&[&[1, 2, 3]]);
        s.move_to_new_page(&id(1), 1).unwrap();
        let draft = s.layout().clone();
        let bad = RawReply::parse(crate::raw::xml_body_to_binary(
            "<dict><key>error</key><string>InvalidService</string></dict>",
        ))
        .unwrap();
        assert!(
            s.reread_keeping_edits(&bad, Arc::new(Grid::default()))
                .is_err()
        );
        assert_eq!(s.layout(), &draft);
        assert!(s.can_undo());
    }

    #[test]
    fn no_edits_make_the_draft_the_new_base() {
        let mut s = read(&[&[1, 2, 3]]);
        let conflicts = s
            .reread_keeping_edits(&reply(&[&[1, 2, 3, 4]]), Arc::new(Grid::default()))
            .unwrap()
            .conflicts;
        assert_eq!(conflicts, vec![]);
        assert_eq!(s.layout(), s.base());
        assert!(!s.can_undo());
    }
}
