//! Marks on the canvas (O§10): the tools that make them, the state that keeps them, and the
//! context a model reads.
//!
//! Three tools share the phone's screen:
//!
//! - **Arrange** is the editor as it was: a drag moves an icon.
//! - **Mark** points at icons for the assistant. A click marks or unmarks an icon. A drag draws a
//!   rectangle around a region.
//! - **Pen** draws freehand. A stroke is thinned once, when the pen lifts (the core's
//!   [`Stroke::new`], Ramer-Douglas-Peucker), and a stroke that ends where it began is a loop that
//!   covers the icons inside it.
//!
//! Marks are notes beside the layout, never edits of it:
//!
//! - nothing here holds a [`Session`](tidy_core::Session), a draft edit or an engine handle, so a
//!   mark cannot change the layout, add a change line or cause a write;
//! - marks follow their icon through the draft's edits by id, and across a read with
//!   [`Annotations::follow`];
//! - the marks, as the model sees them ([`AnnotationContext`]), are published after every change
//!   for the tools layer (see [`Marks::source`]).
//!
//! [`frame`] holds the screen geometry and the hit-tests (a point or a stroke to the icons it
//! names). [`scene`] turns the marks into figures to draw. The element tree is in
//! [`crate::view`].

pub mod frame;
pub mod scene;
mod tidy;

use std::sync::{Arc, Mutex, PoisonError};

use rune::{Drag, Phase};
use tidy_core::annot::{
    AnnotError, AnnotationKind, Annotations, GridPt, GridRect, ProposalId, Stroke, Taken,
};
use tidy_core::{FolderKey, ItemId, Layout, MarkId, PageKey, PhoneRead, Tone};
use tidy_engine::tools::{AnnotationContext, AnnotationSource};

use crate::geo::Rect;
use frame::{Frame, frame_at, item_at};

/// How far the pointer travels before a press in the Mark tool becomes a rectangle, in screen
/// points.
pub const MARQUEE_SLOP: f32 = 4.0;
/// How far the pen moves before it keeps another point, in screen points. A finer line costs
/// points, and the core thins them again.
const PEN_STEP: f32 = 2.5;
/// A stroke whose ends are this close, in cells, and which has body, is a loop.
const LOOP_GAP: f32 = 0.6;
/// A loop needs at least this many raw points: a short wiggle that ends near its start is a line.
const LOOP_MIN_POINTS: usize = 8;
/// A stroke or a rectangle smaller than this, in cells, is a slip of the hand, not a mark.
const MIN_SIZE: f32 = 0.3;

/// What the pointer does on the phone's screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    /// Drag icons: the editor.
    #[default]
    Arrange,
    /// Point at icons and regions.
    Mark,
    /// Draw freehand.
    Pen,
}

impl Tool {
    /// Whether the tool makes marks, so the canvas takes the pointer.
    pub fn marks(self) -> bool {
        self != Tool::Arrange
    }
}

/// What the screen shows to mark: the layout, the page on screen, and the open folder with its
/// panel. `phone` and `read` are the phone's layout as last read and that read: the layout a
/// model reads with `read_layout` (O§9), which the context of the marks names items in.
#[derive(Clone, Copy)]
pub struct Canvas<'a> {
    pub layout: &'a Layout,
    pub page: usize,
    pub open: Option<(FolderKey, Rect)>,
    pub phone: &'a Layout,
    pub read: Option<PhoneRead>,
}

impl Canvas<'_> {
    /// The surfaces on screen: a gesture belongs to them, and ends when the screen turns away.
    fn view(&self) -> View {
        View {
            page: self.layout.pages().get(self.page).map(|p| p.key()),
            open: self.open.map(|(key, _)| key),
        }
    }
}

/// The page and the open folder the screen shows.
#[derive(Clone, Copy, PartialEq, Eq)]
struct View {
    page: Option<PageKey>,
    open: Option<FolderKey>,
}

/// A gesture in flight, and the view it began on.
#[derive(Clone, PartialEq)]
struct Live {
    view: View,
    gesture: Gesture,
}

/// A gesture in flight.
#[derive(Clone, PartialEq)]
enum Gesture {
    /// The pen: the points it has kept, in screen points.
    Pen { frame: Frame, points: Vec<[f32; 2]> },
    /// A press of the Mark tool that has not travelled: a click, so far.
    Press { frame: Option<Frame>, at: [f32; 2] },
    /// A press of the Mark tool that became a rectangle.
    Marquee {
        frame: Frame,
        from: [f32; 2],
        to: [f32; 2],
    },
}

/// One step the person can take back.
///
/// A removal keeps the marks whole (id and layer), and they follow every read like the live marks
/// do, so an undo puts each back as it was, on the item it named.
#[derive(Clone, PartialEq)]
enum Step {
    Added(MarkId),
    Removed(Vec<Taken>),
}

/// Why a mark was not made. The words are shown in the notice under the phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The layer holds its most marks.
    Full,
    /// Anything else the model refuses.
    Other,
}

impl Refused {
    pub fn text(self) -> &'static str {
        match self {
            Refused::Full => "Too many marks. Clear some first.",
            Refused::Other => "That mark did not fit.",
        }
    }
}

impl From<AnnotError> for Refused {
    fn from(e: AnnotError) -> Self {
        match e {
            AnnotError::LayerFull | AnnotError::TooManyLayers => Refused::Full,
            _ => Refused::Other,
        }
    }
}

/// The marks, the tool and the gesture in flight.
pub struct Marks {
    notes: Annotations,
    tool: Tool,
    tone: Tone,
    show_assistant: bool,
    gesture: Option<Live>,
    undo: Vec<Step>,
    /// The read the marks were last carried across.
    read: Option<PhoneRead>,
    published: Arc<Published>,
}

impl Default for Marks {
    fn default() -> Self {
        Self {
            notes: Annotations::new(),
            tool: Tool::Arrange,
            tone: Tone::Note,
            show_assistant: true,
            gesture: None,
            undo: Vec::new(),
            read: None,
            published: Arc::new(Published::default()),
        }
    }
}

impl Marks {
    #[must_use]
    pub fn tool(&self) -> Tool {
        self.tool
    }

    #[must_use]
    pub fn tone(&self) -> Tone {
        self.tone
    }

    /// The marks, for reading.
    #[must_use]
    pub fn notes(&self) -> &Annotations {
        &self.notes
    }

    /// Whether the assistant's marks are drawn.
    #[must_use]
    pub fn show_assistant(&self) -> bool {
        self.show_assistant
    }

    /// Whether a mark can be taken back.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// How many marks the person made.
    #[must_use]
    pub fn user_count(&self) -> usize {
        self.notes
            .layer(Annotations::USER)
            .map_or(0, |l| l.marks().len())
    }

    /// How many marks the assistant made, in all its layers.
    #[must_use]
    pub fn assistant_count(&self) -> usize {
        self.notes.len() - self.user_count()
    }

    /// The tools layer's view of the marks: install it with `ModelTools::set_annotations`. It
    /// holds the context as of the last change, so a tool call never waits for the editor.
    #[must_use]
    pub fn source(&self) -> Arc<dyn AnnotationSource> {
        self.published.clone()
    }

    /// Choose a tool. A gesture in flight is dropped.
    pub fn set_tool(&mut self, tool: Tool) {
        self.tool = tool;
        self.gesture = None;
    }

    /// What a new mark of the Mark tool says.
    pub fn set_tone(&mut self, tone: Tone) {
        self.tone = tone;
    }

    pub fn set_show_assistant(&mut self, show: bool) {
        self.show_assistant = show;
    }

    // ---- gestures --------------------------------------------------------------------------

    /// One phase of a drag on the canvas, with the tool as it is. A gesture whose view the screen
    /// left (another page, a folder opened or closed) is dropped: it would mark what is not shown.
    ///
    /// # Errors
    ///
    /// [`Refused`] when a mark that the gesture made does not fit the model's limits.
    pub fn drag(&mut self, scene: &Canvas<'_>, d: &Drag) -> Result<(), Refused> {
        let at = [d.start_x + d.dx, d.start_y + d.dy];
        if d.phase != Phase::Down
            && self
                .gesture
                .as_ref()
                .is_some_and(|g| g.view != scene.view())
        {
            self.gesture = None;
        }
        match d.phase {
            Phase::Down => self.press(scene, [d.start_x, d.start_y]),
            Phase::Move => self.travel(at),
            Phase::Up if d.cancelled() => self.gesture = None,
            Phase::Up => return self.release(scene, at),
        }
        Ok(())
    }

    fn press(&mut self, scene: &Canvas<'_>, at: [f32; 2]) {
        let frame = frame_at(scene.layout, scene.page, scene.open, at);
        let gesture = match (self.tool, frame) {
            (Tool::Arrange, _) | (Tool::Pen, None) => None,
            (Tool::Pen, Some(frame)) => Some(Gesture::Pen {
                frame,
                points: vec![at],
            }),
            (Tool::Mark, frame) => Some(Gesture::Press { frame, at }),
        };
        self.gesture = gesture.map(|gesture| Live {
            view: scene.view(),
            gesture,
        });
    }

    fn travel(&mut self, at: [f32; 2]) {
        self.gesture = self.gesture.take().map(|Live { view, gesture }| Live {
            view,
            gesture: Self::travelled(gesture, at),
        });
    }

    fn travelled(gesture: Gesture, at: [f32; 2]) -> Gesture {
        match gesture {
            Gesture::Pen { frame, mut points } => {
                let last = points.last().copied().unwrap_or(at);
                let room = points.len() < tidy_core::annot::MAX_RAW_POINTS;
                if room && distance(last, at) >= PEN_STEP {
                    // A stroke that leaves the surface ends on its edge.
                    points.push(at);
                }
                Gesture::Pen { frame, points }
            }
            Gesture::Press {
                frame: Some(frame),
                at: from,
            } if distance(from, at) >= MARQUEE_SLOP => Gesture::Marquee {
                frame,
                from,
                to: at,
            },
            Gesture::Marquee { frame, from, .. } => Gesture::Marquee {
                frame,
                from,
                to: at,
            },
            other @ Gesture::Press { .. } => other,
        }
    }

    fn release(&mut self, scene: &Canvas<'_>, at: [f32; 2]) -> Result<(), Refused> {
        self.travel(at);
        let Some(Live { gesture, .. }) = self.gesture.take() else {
            return Ok(());
        };
        let done = match gesture {
            Gesture::Pen { frame, points } => self.finish_pen(&frame, &points),
            Gesture::Press {
                frame: Some(frame),
                at,
            } => item_at(scene.layout, &frame, at).map_or(Ok(()), |item| self.toggle_item(item)),
            Gesture::Marquee { frame, from, to } => self.finish_region(&frame, from, to),
            Gesture::Press { frame: None, .. } => Ok(()),
        };
        self.publish(scene);
        done
    }

    fn finish_pen(&mut self, frame: &Frame, points: &[[f32; 2]]) -> Result<(), Refused> {
        let grid: Vec<GridPt> = points.iter().map(|p| frame.to_grid(*p)).collect();
        let Some(bounds) = GridRect::bounds(&grid) else {
            return Ok(());
        };
        if grid.len() < 2 || bounds.w().max(bounds.h()) < MIN_SIZE {
            return Ok(());
        }
        let closed = is_loop(&grid, bounds);
        let Ok(stroke) = Stroke::new(frame.surface(), &grid, closed) else {
            return Ok(());
        };
        let id = self.notes.add_user(AnnotationKind::Stroke(stroke))?;
        self.undo.push(Step::Added(id));
        Ok(())
    }

    fn finish_region(
        &mut self,
        frame: &Frame,
        from: [f32; 2],
        to: [f32; 2],
    ) -> Result<(), Refused> {
        let rect = GridRect::from_corners(frame.to_grid(from), frame.to_grid(to));
        if rect.w() < MIN_SIZE || rect.h() < MIN_SIZE {
            return Ok(());
        }
        let id = self.notes.add_user(AnnotationKind::Region {
            on: frame.surface(),
            rect,
            note: None,
            tone: self.tone,
        })?;
        self.undo.push(Step::Added(id));
        Ok(())
    }

    /// Mark `item`, or take its mark back when it has one of the person's.
    fn toggle_item(&mut self, item: ItemId) -> Result<(), Refused> {
        if let Some(id) = self.user_item_mark(&item) {
            self.remove_marks(&[id]);
            return Ok(());
        }
        let id = self.notes.add_user(AnnotationKind::Item {
            item,
            note: None,
            tone: self.tone,
        })?;
        self.undo.push(Step::Added(id));
        Ok(())
    }

    fn user_item_mark(&self, item: &ItemId) -> Option<MarkId> {
        let layer = self.notes.layer(Annotations::USER)?;
        layer.marks().iter().find_map(|m| match m.kind() {
            Some(AnnotationKind::Item { item: i, .. }) if i == item => Some(m.id()),
            _ => None,
        })
    }

    // ---- what the person can undo ---------------------------------------------------------

    /// The gesture in flight, as a figure to draw, while the screen shows the view it began on.
    #[must_use]
    pub fn draft_figure(&self, scene: &Canvas<'_>) -> Option<scene::Figure> {
        let live = self.gesture.as_ref().filter(|g| g.view == scene.view())?;
        scene::draft(&live.gesture)
    }

    /// Take the last mark, or removal, back. `true` when there was one.
    ///
    /// A removed mark goes back with its id, to its layer: the person's or the assistant's. One
    /// whose layer is gone (a retired proposal) stays gone.
    pub fn undo(&mut self, scene: &Canvas<'_>) -> bool {
        let Some(step) = self.undo.pop() else {
            return false;
        };
        match step {
            Step::Added(id) => {
                self.notes.remove(id);
            }
            Step::Removed(taken) => {
                for t in taken {
                    let _ = self.notes.put_back(t);
                }
            }
        }
        self.publish(scene);
        true
    }

    /// Remove the person's marks. One undo brings them back.
    pub fn clear(&mut self, scene: &Canvas<'_>) {
        let ids: Vec<MarkId> = self
            .notes
            .layer(Annotations::USER)
            .map(|l| {
                l.marks()
                    .iter()
                    .map(tidy_core::annot::Annotation::id)
                    .collect()
            })
            .unwrap_or_default();
        self.remove_marks(&ids);
        self.publish(scene);
    }

    /// Remove one mark, the assistant's or the person's. One undo brings it back.
    pub fn remove(&mut self, id: MarkId, scene: &Canvas<'_>) {
        self.remove_marks(&[id]);
        self.publish(scene);
    }

    fn remove_marks(&mut self, ids: &[MarkId]) {
        let taken: Vec<Taken> = ids.iter().filter_map(|id| self.notes.take(*id)).collect();
        if !taken.is_empty() {
            self.undo.push(Step::Removed(taken));
        }
    }

    // ---- the assistant's marks ------------------------------------------------------------

    /// Add a mark of the assistant, to its layer for `proposal` or to its own. The assistant has
    /// no way to reach the person's layer.
    ///
    /// # Errors
    ///
    /// [`Refused`] when the layer is full.
    pub fn add_assistant(
        &mut self,
        kind: AnnotationKind,
        proposal: Option<ProposalId>,
        scene: &Canvas<'_>,
    ) -> Result<MarkId, Refused> {
        let id = self.notes.add_assistant(kind, proposal)?;
        self.publish(scene);
        Ok(id)
    }

    /// Remove the marks of a proposal that is no longer the draft.
    pub fn retire_proposal(&mut self, proposal: &ProposalId, scene: &Canvas<'_>) -> usize {
        let n = self.notes.retire_proposal(proposal);
        self.publish(scene);
        n
    }

    // ---- following the layout -------------------------------------------------------------

    /// The draft changed from `before` to the scene's layout. After a read of the phone the marks
    /// follow their items across it ([`Annotations::follow`]), and so do the marks an undo can put
    /// back; an edit of the draft keeps every id and needs no work. A gesture in flight ends when
    /// the layout or the read changed: what it pointed at may be elsewhere. The context is
    /// published again either way.
    pub fn synced(&mut self, before: &Layout, scene: &Canvas<'_>) {
        let after = scene.layout;
        let new_read = scene.read != self.read;
        if new_read && self.read.is_some() {
            self.notes.follow(before, after);
            let removed = self
                .undo
                .iter_mut()
                .filter_map(|s| match s {
                    Step::Removed(taken) => Some(taken),
                    Step::Added(_) => None,
                })
                .flatten();
            Annotations::follow_taken(removed, before, after);
        }
        if new_read || before != after {
            self.gesture = None;
        }
        self.read = scene.read;
        self.publish(scene);
    }

    // ---- the context a model reads --------------------------------------------------------

    /// The marks as the tools layer gives them to a model: worked out on the phone's layout as last
    /// read, the one `read_layout` shows, and stamped with that read's `base`.
    ///
    /// An edit not yet applied moves an icon on the screen only: the context says where the
    /// phone has it, as `read_layout` does, so a model's `propose` (which edits that read) and its
    /// marks agree.
    #[must_use]
    pub fn context(&self, scene: &Canvas<'_>) -> AnnotationContext {
        let base = scene.read.map(|r| r.content.to_hex());
        AnnotationContext::of(&self.notes, scene.phone, base.as_deref())
    }

    fn publish(&self, scene: &Canvas<'_>) {
        *self
            .published
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = self.context(scene);
    }
}

/// The marks as of the last change, for the tools layer.
#[derive(Default)]
struct Published(Mutex<AnnotationContext>);

impl AnnotationSource for Published {
    fn context(&self) -> AnnotationContext {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Whether the stroke ends where it began, with room between: a lasso.
fn is_loop(points: &[GridPt], bounds: GridRect) -> bool {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return false;
    };
    let gap = (first.x() - last.x()).hypot(first.y() - last.y());
    points.len() >= LOOP_MIN_POINTS && bounds.w().min(bounds.h()) >= MIN_SIZE && gap <= LOOP_GAP
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}
