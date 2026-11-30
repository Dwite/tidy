//! One editing session of one phone: the current layout, undo and redo, and the only key
//! allocator (G5, O§2.5, O§12).
//!
//! Every read and every edit that makes a page or a folder goes through a [`Session`], so all
//! [`PageKey`](crate::PageKey) and [`FolderKey`](crate::FolderKey) values of a session come from
//! one counter. The counter is not part of an undo entry: undo restores a layout, it never
//! rewinds the counter. So a key is handed out once per session, and an annotation on a page or
//! folder that undo, an edit or a re-read removed stays orphaned. It never attaches to something
//! new.

use std::sync::Arc;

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
    history: History,
}

impl Session {
    /// Start a session from the first read of a phone.
    pub fn read(reply: &RawReply, grid: Arc<Grid>) -> Result<(Self, Vec<DecodeNote>), DecodeError> {
        let mut keys = KeyAlloc::new();
        let (layout, notes) = decode(reply, grid, None, &mut keys)?;
        Ok((
            Self {
                keys,
                history: History::new(layout),
            },
            notes,
        ))
    }

    /// Read the same phone again. Pages and folders that match the current layout without
    /// ambiguity keep their keys (G5). Others get keys this session never handed out.
    ///
    /// The phone is the new base, so undo and redo are cleared. On `Err` nothing changes.
    pub fn reread(
        &mut self,
        reply: &RawReply,
        grid: Arc<Grid>,
    ) -> Result<Vec<DecodeNote>, DecodeError> {
        let (layout, notes) = decode(reply, grid, Some(self.history.layout()), &mut self.keys)?;
        self.history = History::new(layout);
        Ok(notes)
    }

    pub fn layout(&self) -> &Layout {
        self.history.layout()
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
