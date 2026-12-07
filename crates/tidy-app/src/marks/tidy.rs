//! The editor's side of the marks: the handlers the view calls, and what they refuse while a
//! drag or a sheet owns the pointer.

use rune::{Drag, Tx};
use tidy_core::annot::{AnnotationKind, ProposalId};
use tidy_core::{MarkId, Tone};

use super::scene::Figure;
use super::{Canvas, Refused, Tool};
use crate::sheet::Sheet;
use crate::state::Tidy;

impl Tidy {
    /// Whether a mark can be made now: no icon is held and no sheet is open.
    fn can_mark(&self) -> bool {
        self.carry().is_none() && matches!(self.sheet(), Sheet::Closed)
    }

    /// One phase of a drag on the canvas of the Mark or the Pen tool.
    pub fn mark_drag(&mut self, d: &Drag, tx: &mut Tx) {
        if !self.can_mark() {
            return;
        }
        let now = tx.clock();
        if let Err(refused) = self.with_marks(|m, scene| m.drag(scene, d)) {
            self.say(refused.text(), now);
        }
    }

    /// Choose the tool. A sheet or a held icon keeps the one in use.
    pub fn set_tool(&mut self, tool: Tool) {
        if self.can_mark() {
            self.with_marks(|m, _| m.set_tool(tool));
        }
    }

    /// What a new mark of the Mark tool says.
    pub fn set_tone(&mut self, tone: Tone) {
        self.with_marks(|m, _| m.set_tone(tone));
    }

    /// Show or hide the assistant's marks.
    pub fn set_show_assistant_marks(&mut self, show: bool) {
        self.with_marks(|m, _| m.set_show_assistant(show));
    }

    /// Take the last mark back. `true` when there was one.
    pub fn undo_mark(&mut self) -> bool {
        self.can_mark() && self.with_marks(|m, scene| m.undo(scene.layout))
    }

    /// Remove the person's marks.
    pub fn clear_marks(&mut self) {
        if self.can_mark() {
            self.with_marks(|m, scene| m.clear(scene.layout));
        }
    }

    /// Remove one mark.
    pub fn remove_mark(&mut self, id: MarkId) {
        if self.can_mark() {
            self.with_marks(|m, scene| m.remove(id, scene.layout));
        }
    }

    /// Add a mark of the assistant (its own layer, or the layer of `proposal`). The assistant's
    /// marks are drawn apart from the person's, and never change the layout.
    ///
    /// # Errors
    ///
    /// [`Refused`] when the layer is full.
    pub fn add_assistant_mark(
        &mut self,
        kind: AnnotationKind,
        proposal: Option<ProposalId>,
    ) -> Result<MarkId, Refused> {
        self.with_marks(|m, scene| m.add_assistant(kind, proposal, scene.layout))
    }

    /// The figures of every mark on the screen now, and then the gesture in flight.
    #[must_use]
    pub fn mark_figures(&self) -> Vec<Figure> {
        let scene = self.mark_canvas();
        let mut out = self.marks().figures(&scene);
        out.extend(self.marks().draft_figure());
        out
    }

    /// The scene the marks are made and drawn on.
    #[must_use]
    pub fn mark_canvas(&self) -> Canvas<'_> {
        let open = self
            .open_folder()
            .and_then(|k| self.folder(k))
            .map(|f| (f.key(), crate::geo::panel_rect(f.icons().count())));
        Canvas {
            layout: self.draft(),
            page: self.page(),
            open,
        }
    }
}
