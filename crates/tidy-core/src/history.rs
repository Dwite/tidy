//! Undo and redo: stacks of whole [`Layout`] values (O§12).
//!
//! A `Layout` shares its pages by `Arc`, so a stack entry costs one pointer per page plus the
//! pages the edit changed.

use crate::layout::Layout;

/// Entries kept in the undo stack. The oldest is dropped past this.
pub const UNDO_DEPTH: usize = 256;

/// The current layout and its undo and redo stacks.
#[derive(Clone, Debug)]
pub struct History {
    current: Layout,
    undo: Vec<Layout>,
    redo: Vec<Layout>,
    depth: usize,
}

impl History {
    pub fn new(layout: Layout) -> Self {
        Self::with_depth(layout, UNDO_DEPTH)
    }

    /// Keep at most `depth` undo entries. A depth of 0 turns undo off.
    pub fn with_depth(layout: Layout, depth: usize) -> Self {
        Self {
            current: layout,
            undo: Vec::new(),
            redo: Vec::new(),
            depth,
        }
    }

    pub fn layout(&self) -> &Layout {
        &self.current
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// The undo entries, oldest first: the layouts undo walks back through.
    pub(crate) fn steps(&self) -> &[Layout] {
        &self.undo
    }

    /// Run an edit. On `Ok` the result becomes current, the old layout goes on the undo stack and
    /// the redo stack is cleared. On `Err` nothing changes.
    pub fn apply<E>(
        &mut self,
        edit: impl FnOnce(&Layout) -> Result<Layout, E>,
    ) -> Result<&Layout, E> {
        let next = edit(&self.current)?;
        self.push(next);
        Ok(&self.current)
    }

    /// Like [`History::apply`], for an edit that also returns a value (`to_library`).
    pub fn apply_with<T, E>(
        &mut self,
        edit: impl FnOnce(&Layout) -> Result<(Layout, T), E>,
    ) -> Result<T, E> {
        let (next, out) = edit(&self.current)?;
        self.push(next);
        Ok(out)
    }

    /// Make `next` current. The old layout goes on the undo stack and redo is cleared.
    pub(crate) fn push(&mut self, next: Layout) {
        let old = std::mem::replace(&mut self.current, next);
        self.redo.clear();
        if self.depth > 0 {
            if self.undo.len() == self.depth {
                self.undo.remove(0);
            }
            self.undo.push(old);
        }
    }

    /// Step back. Returns `false` when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.current, prev));
        true
    }

    /// Step forward. Returns `false` when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(std::mem::replace(&mut self.current, next));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{Container, EditError, Place};
    use crate::id::KeyAlloc;
    use crate::testkit::{apps_page, dock, id, layout};

    fn start() -> Layout {
        let mut k = KeyAlloc::new();
        layout(dock(&[90]), vec![apps_page(&mut k, 1, 3)])
    }

    fn to_dock(n: u32) -> impl FnOnce(&Layout) -> Result<Layout, EditError> {
        move |l| {
            l.move_item(
                &id(n),
                Place {
                    container: Container::Dock,
                    index: 0,
                },
            )
        }
    }

    #[test]
    fn apply_undo_redo() {
        let l0 = start();
        let mut h = History::new(l0.clone());
        assert!(!h.can_undo());
        h.apply(to_dock(1)).unwrap();
        h.apply(to_dock(2)).unwrap();
        let l2 = h.layout().clone();
        assert_eq!(l2.dock().len(), 3);
        assert!(h.undo());
        assert_eq!(h.layout().dock().len(), 2);
        assert!(h.undo());
        assert_eq!(h.layout(), &l0);
        assert!(!h.undo());
        assert!(h.redo());
        assert!(h.redo());
        assert_eq!(h.layout(), &l2);
        assert!(!h.redo());
    }

    #[test]
    fn a_new_edit_clears_redo() {
        let mut h = History::new(start());
        h.apply(to_dock(1)).unwrap();
        assert!(h.undo());
        assert!(h.can_redo());
        h.apply(to_dock(2)).unwrap();
        assert!(!h.can_redo());
    }

    #[test]
    fn a_failed_edit_changes_nothing() {
        let mut h = History::new(start());
        let before = h.layout().clone();
        assert!(h.apply(to_dock(77)).is_err());
        assert_eq!(h.layout(), &before);
        assert!(!h.can_undo());
    }

    #[test]
    fn undo_depth_is_capped() {
        let mut h = History::with_depth(start(), 2);
        h.apply(to_dock(1)).unwrap();
        h.apply(to_dock(2)).unwrap();
        h.apply(to_dock(3)).unwrap();
        assert!(h.undo());
        assert!(h.undo());
        assert!(!h.undo());
        assert_eq!(h.layout().dock().len(), 2);
        let mut off = History::with_depth(start(), 0);
        off.apply(to_dock(1)).unwrap();
        assert!(!off.can_undo());
    }

    #[test]
    fn apply_with_returns_the_value() {
        let mut h = History::new(start());
        let icon = h.apply_with(|l| l.to_library(&id(2))).unwrap();
        assert_eq!(icon.id(), &id(2));
        assert_eq!(h.layout().pages()[0].tiles().len(), 2);
        assert!(h.undo());
        assert_eq!(h.layout().pages()[0].tiles().len(), 3);
    }

    #[test]
    fn undo_stack_shares_pages() {
        let mut k = KeyAlloc::new();
        let l = layout(
            vec![],
            (0..15).map(|i| apps_page(&mut k, i * 10, 4)).collect(),
        );
        let mut h = History::new(l.clone());
        h.apply(to_dock(0)).unwrap();
        assert!(h.undo());
        assert!(
            h.layout()
                .pages()
                .iter()
                .zip(l.pages())
                .all(|(a, b)| std::sync::Arc::ptr_eq(a, b))
        );
    }
}
