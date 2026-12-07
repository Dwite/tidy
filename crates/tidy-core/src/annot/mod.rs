//! Annotations (O§10): the marks a person, and the assistant, draw on a Home Screen layout.
//!
//! This is the pure model. The canvas tools and the overlays come later.
//!
//! # Shape
//!
//! [`Annotations`] holds [`Layer`]s: the user's layer, the assistant's own layer, and one more
//! assistant layer for each proposal that asked for marks ([`Author::Assistant`]). A layer holds
//! [`Annotation`]s, each with an id and a [`AnnotationKind`]:
//!
//! | Kind | Anchor | Use |
//! |---|---|---|
//! | `Item` | an [`ItemId`]: an icon, a folder or a widget | "keep this", "move this" |
//! | `Whole` | a [`Surface`]: the dock, a page ([`PageKey`]) or a folder page ([`FolderKey`] and page) | "tidy this page" |
//! | `Region` | a surface and a [`GridRect`] | "these two rows" |
//! | `Stroke` | a surface and freehand points | "group these" |
//! | `Arrow` | two [`Anchor`]s | "from here to there" |
//! | `Text` | a surface and a point | a note placed on the canvas |
//!
//! Every kind but `Text` may carry a [`Note`]. Coordinates are grid units on a surface, so a mark
//! keeps its place at any window size (see [`geom`]).
//!
//! # Following the layout
//!
//! A mark names its target by a key: an [`ItemId`], a [`PageKey`] or a [`FolderKey`].
//! [`Annotations::resolve`] looks every mark up in the current [`Layout`] and reports each mark
//! whose target is gone as an [`Orphan`]. An orphan is kept, shown in a side list, and never
//! dropped by this module: only [`Annotations::remove`] and [`Annotations::retire_proposal`]
//! remove marks. Resolution is derived each time, so a mark whose target comes back is live again.
//!
//! Safety rule: a mark on the wrong target is worse than an orphan. When the identity of a target
//! is ambiguous, the mark is an orphan ([`Gone::Ambiguous`]), never attached to a guess.
//!
//! - Edits of the draft keep every key and id: a mark follows its target with no work here.
//! - A read keeps page and folder keys (O§2.5), but numbers identical items ([`ItemId::Anon`]) again
//!   in reading order. After a read replaced the layout, [`Annotations::follow`] carries each
//!   such id to the item it now names, or makes the mark an orphan.
//! - Keys are session numbers. The stored form ([`Annotations::to_json`]) holds no key: it holds a
//!   content signature of each page and folder a mark names, scoped to the phone and its grid.
//!   [`Annotations::from_json`] binds a mark to a page or a folder of the new session only when
//!   exactly one has the signature. A mark that does not bind is an *unbound* orphan: it keeps its
//!   signatures, is written back as it was read, and binds again when a later layout has exactly
//!   one match ([`Annotations::follow`]).
//!
//! # Limits
//!
//! Every limit has a constant here. A limit that a person can hit rejects the mark with an
//! [`AnnotError`] and changes nothing: no mark is dropped to make room. Output has byte caps too:
//! the stored form refuses to write more than its reader reads ([`MAX_JSON_BYTES`]), the context
//! keeps to a caller's budget and counts what it leaves out ([`ContextLimits`]), and
//! [`simplify`] refuses more than [`MAX_RAW_POINTS`] points.
//!
//! # Untrusted text (G17)
//!
//! Notes are typed by a person or written by the assistant. They are [`PrivateText`]: `Debug` shows
//! their length, and [`AnnotationContext`] puts them in a JSON string field, never in a sentence.

mod bind;
mod context;
mod disk;
pub mod geom;
mod item_ref;
mod resolve;
mod stroke;

use std::fmt;

use crate::device::Udid;
use crate::id::{FolderKey, ItemId, PageKey};
use crate::text::PrivateText;
use crate::{Cell, Layout};

pub use context::{
    AnnotationContext, ContextLimits, ContextScope, DEFAULT_CONTEXT_BYTES, MAX_CONTEXT_ID_BYTES,
    MAX_CONTEXT_NOTE_BYTES, MIN_CONTEXT_BYTES, SCHEMA,
};
pub use disk::{ANNOTATIONS_VERSION, DiskError, MAX_JSON_BYTES};
pub use geom::{
    BadCoord, Geometry, GeometryError, GridPt, GridRect, Hit, MAX_COORD, Slot, folder_dims,
};
pub use item_ref::{ItemRef, ItemRefError};
pub use resolve::{Gone, Orphan, Resolution, Resolved};
pub use stroke::{
    DEFAULT_EPS, DEFAULT_WIDTH, MAX_RAW_POINTS, MAX_STROKE_POINTS, MAX_WIDTH, Stroke, StrokeError,
    simplify,
};

/// Most layers: the user's, the assistant's own, and 14 for proposals.
pub const MAX_LAYERS: usize = 16;

/// Most annotations in one layer.
pub const MAX_MARKS_PER_LAYER: usize = 256;

/// Longest note or text, in bytes.
pub const MAX_NOTE_BYTES: usize = 1024;

/// Id of a layer. Counted up by [`Annotations`], never reused in one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayerId(u32);

impl LayerId {
    pub fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for LayerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "l{}", self.0)
    }
}

/// Id of an annotation. Counted up by [`Annotations`], never reused in one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MarkId(u32);

impl MarkId {
    pub fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for MarkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "m{}", self.0)
    }
}

/// The id of the proposal (the draft change) an assistant layer belongs to: a content hash of the
/// plan, made by the layer that makes plans. Here it is 32 opaque bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProposalId([u8; 32]);

impl ProposalId {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub(crate) fn to_hex(self) -> String {
        use fmt::Write as _;
        self.0.iter().fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }

    pub(crate) fn from_hex(s: &str) -> Option<Self> {
        Some(Self(hex32(s)?))
    }
}

impl fmt::Debug for ProposalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ProposalId({:02x}{:02x}..)", self.0[0], self.0[1])
    }
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

/// `N` bytes from `2 * N` lower-case hex digits.
pub(crate) fn hex_bytes<const N: usize>(s: &str) -> Option<[u8; N]> {
    let b = s.as_bytes();
    if b.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = hex_digit(b[2 * i])? << 4 | hex_digit(b[2 * i + 1])?;
    }
    Some(out)
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    hex_bytes::<32>(s)
}

/// A note or a text: user or assistant text of at most [`MAX_NOTE_BYTES`] bytes. Private text
/// (G17): `Debug` shows the length only.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Note(PrivateText);

impl Note {
    pub fn new(text: &str) -> Result<Self, AnnotError> {
        if text.len() > MAX_NOTE_BYTES {
            return Err(AnnotError::NoteTooLong);
        }
        Ok(Self(PrivateText::from(text)))
    }

    /// The text, for program logic: encode, compare.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// The text, for a person who asked to see it.
    pub fn reveal(&self) -> &str {
        self.0.reveal()
    }
}

/// Who made a layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Author {
    User,
    /// The assistant. `proposal` is the draft change its marks explain, or `None` for its own
    /// general layer.
    Assistant {
        proposal: Option<ProposalId>,
    },
}

/// Where a mark is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Surface {
    Dock,
    Page(PageKey),
    /// One page of a folder. `page` counts from 0.
    Folder {
        folder: FolderKey,
        page: u16,
    },
}

impl Surface {
    /// The first page of a folder.
    pub const fn folder(folder: FolderKey) -> Self {
        Self::Folder { folder, page: 0 }
    }
}

/// What a mark says about its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Note,
    Keep,
    Move,
    Remove,
}

/// One end of an arrow.
#[derive(Clone, Debug, PartialEq)]
pub enum Anchor {
    Item(ItemId),
    Cell { on: Surface, cell: Cell },
    Point { on: Surface, at: GridPt },
}

/// What an annotation is.
#[derive(Clone, Debug, PartialEq)]
pub enum AnnotationKind {
    Item {
        item: ItemId,
        note: Option<Note>,
        tone: Tone,
    },
    Whole {
        on: Surface,
        note: Option<Note>,
        tone: Tone,
    },
    Region {
        on: Surface,
        rect: GridRect,
        note: Option<Note>,
        tone: Tone,
    },
    Stroke(Stroke),
    Arrow {
        from: Anchor,
        to: Anchor,
        note: Option<Note>,
    },
    Text {
        on: Surface,
        at: GridPt,
        text: Note,
    },
}

impl AnnotationKind {
    /// The kind's word in the context and the stored form: `item`, `surface`, `region`,
    /// `stroke`, `arrow` or `text`.
    pub fn name(&self) -> &'static str {
        match self {
            AnnotationKind::Item { .. } => "item",
            AnnotationKind::Whole { .. } => "surface",
            AnnotationKind::Region { .. } => "region",
            AnnotationKind::Stroke(_) => "stroke",
            AnnotationKind::Arrow { .. } => "arrow",
            AnnotationKind::Text { .. } => "text",
        }
    }
}

/// One mark: an id and what it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Annotation {
    id: MarkId,
    body: Body,
}

/// A bound mark names keys of the current session. An unbound one holds the signatures it was
/// stored with, because no page or folder of the layout matched them exactly once.
#[derive(Clone, Debug, PartialEq)]
enum Body {
    Bound(AnnotationKind),
    Unbound(Box<bind::Unbound>),
}

impl Annotation {
    pub fn id(&self) -> MarkId {
        self.id
    }

    /// What the mark is, in this session's keys. `None` while the mark is unbound: it names a page,
    /// a folder or an item that no layout since the read matched exactly once. Its stored form is
    /// kept and written back unchanged.
    pub fn kind(&self) -> Option<&AnnotationKind> {
        match &self.body {
            Body::Bound(k) => Some(k),
            Body::Unbound(_) => None,
        }
    }

    /// The kind's word, bound or not. See [`AnnotationKind::name`].
    pub fn kind_name(&self) -> &'static str {
        match &self.body {
            Body::Bound(k) => k.name(),
            Body::Unbound(u) => u.kind_name(),
        }
    }

    pub(crate) fn bound(id: MarkId, kind: AnnotationKind) -> Self {
        Self {
            id,
            body: Body::Bound(kind),
        }
    }
}

/// A mark taken out of its layer by [`Annotations::take`]: its id, its layer and what it is, kept
/// to put back with [`Annotations::put_back`].
#[derive(Clone, Debug, PartialEq)]
pub struct Taken {
    layer: LayerId,
    mark: Annotation,
}

impl Taken {
    pub fn id(&self) -> MarkId {
        self.mark.id
    }

    /// The layer it came from, and goes back to.
    pub fn layer(&self) -> LayerId {
        self.layer
    }

    pub fn mark(&self) -> &Annotation {
        &self.mark
    }
}

/// The marks of one author, shown or hidden together.
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    id: LayerId,
    author: Author,
    marks: Vec<Annotation>,
    visible: bool,
}

impl Layer {
    pub fn id(&self) -> LayerId {
        self.id
    }

    pub fn author(&self) -> Author {
        self.author
    }

    /// The marks, oldest first.
    pub fn marks(&self) -> &[Annotation] {
        &self.marks
    }

    /// A hidden layer is kept and resolved but not drawn, and not sent to a model.
    pub fn visible(&self) -> bool {
        self.visible
    }
}

/// Why a mark cannot be added, or a change cannot be made. The collection is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AnnotError {
    #[error("a note or text is at most {MAX_NOTE_BYTES} bytes")]
    NoteTooLong,
    #[error("a layer holds at most {MAX_MARKS_PER_LAYER} marks")]
    LayerFull,
    #[error("there are at most {MAX_LAYERS} layers")]
    TooManyLayers,
    #[error("no more ids")]
    IdsExhausted,
    #[error("no such mark")]
    NoSuchMark,
    #[error("the mark is in the user's layer")]
    NotAssistant,
    #[error("the mark's layer is gone")]
    NoSuchLayer,
    #[error("the mark's id is in use")]
    IdInUse,
}

/// All the marks of one phone's layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Annotations {
    layers: Vec<Layer>,
    next_layer: u32,
    next_mark: u32,
}

impl Default for Annotations {
    fn default() -> Self {
        Self::new()
    }
}

impl Annotations {
    /// The user's layer ([`Annotations::USER`]) and the assistant's own layer
    /// ([`Annotations::ASSISTANT`]), both empty and visible.
    pub fn new() -> Self {
        let layer = |id, author| Layer {
            id: LayerId(id),
            author,
            marks: Vec::new(),
            visible: true,
        };
        Self {
            layers: vec![
                layer(1, Author::User),
                layer(2, Author::Assistant { proposal: None }),
            ],
            next_layer: 3,
            next_mark: 1,
        }
    }

    /// The user's layer.
    pub const USER: LayerId = LayerId(1);

    /// The assistant's own layer, the one for marks that explain no proposal.
    pub const ASSISTANT: LayerId = LayerId(2);

    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    pub fn layer(&self, id: LayerId) -> Option<&Layer> {
        self.layers.iter().find(|l| l.id == id)
    }

    /// Every mark with its layer, layer by layer, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = (&Layer, &Annotation)> {
        self.layers
            .iter()
            .flat_map(|l| l.marks.iter().map(move |m| (l, m)))
    }

    /// The mark and its layer.
    pub fn find(&self, id: MarkId) -> Option<(&Layer, &Annotation)> {
        self.iter().find(|(_, m)| m.id == id)
    }

    /// How many marks there are in all layers.
    pub fn len(&self) -> usize {
        self.layers.iter().map(|l| l.marks.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.layers.iter().all(|l| l.marks.is_empty())
    }

    /// Add a mark to the user's layer.
    pub fn add_user(&mut self, kind: AnnotationKind) -> Result<MarkId, AnnotError> {
        self.add_to(Self::USER, kind)
    }

    /// Add a mark to the assistant's layer for `proposal`, or to its own layer for `None`. A layer
    /// for a new proposal is made on the first mark. This is the only way the assistant adds a
    /// mark, and it cannot reach the user's layer.
    pub fn add_assistant(
        &mut self,
        kind: AnnotationKind,
        proposal: Option<ProposalId>,
    ) -> Result<MarkId, AnnotError> {
        let author = Author::Assistant { proposal };
        let existing = self
            .layers
            .iter()
            .find(|l| l.author == author)
            .map(|l| l.id);
        if let Some(id) = existing {
            return self.add_to(id, kind);
        }
        if self.layers.len() >= MAX_LAYERS {
            return Err(AnnotError::TooManyLayers);
        }
        let id = LayerId(self.next_layer);
        let next_layer = self
            .next_layer
            .checked_add(1)
            .ok_or(AnnotError::IdsExhausted)?;
        let mark = self.take_mark()?;
        self.next_layer = next_layer;
        self.layers.push(Layer {
            id,
            author,
            marks: vec![Annotation::bound(mark, kind)],
            visible: true,
        });
        Ok(mark)
    }

    fn take_mark(&mut self) -> Result<MarkId, AnnotError> {
        let id = MarkId(self.next_mark);
        self.next_mark = self
            .next_mark
            .checked_add(1)
            .ok_or(AnnotError::IdsExhausted)?;
        Ok(id)
    }

    fn add_to(&mut self, layer: LayerId, kind: AnnotationKind) -> Result<MarkId, AnnotError> {
        let at = self
            .layers
            .iter()
            .position(|l| l.id == layer)
            .ok_or(AnnotError::NoSuchMark)?;
        if self.layers[at].marks.len() >= MAX_MARKS_PER_LAYER {
            return Err(AnnotError::LayerFull);
        }
        let id = self.take_mark()?;
        self.layers[at].marks.push(Annotation::bound(id, kind));
        Ok(id)
    }

    /// Remove a mark of any layer. The only way, besides [`Annotations::retire_proposal`], a mark
    /// leaves.
    pub fn remove(&mut self, id: MarkId) -> Option<Annotation> {
        for l in &mut self.layers {
            if let Some(at) = l.marks.iter().position(|m| m.id == id) {
                return Some(l.marks.remove(at));
            }
        }
        None
    }

    /// Take a mark out of its layer, to put it back later with [`Annotations::put_back`]: an undo
    /// of a removal. The mark keeps its id and its layer.
    pub fn take(&mut self, id: MarkId) -> Option<Taken> {
        self.layers.iter_mut().find_map(|l| {
            let at = l.marks.iter().position(|m| m.id == id)?;
            Some(Taken {
                layer: l.id,
                mark: l.marks.remove(at),
            })
        })
    }

    /// Put a taken mark back into its layer, with its id, in id order (oldest first). Carry it
    /// across every read since it was taken ([`Annotations::follow_taken`]) first, so it names
    /// what it named when it was taken, or is an orphan.
    ///
    /// # Errors
    ///
    /// [`AnnotError::NoSuchLayer`] when its layer is gone (a retired proposal),
    /// [`AnnotError::LayerFull`] when the layer has no room, and [`AnnotError::IdInUse`] when a
    /// mark with its id is in the set. The set is unchanged.
    pub fn put_back(&mut self, taken: Taken) -> Result<MarkId, AnnotError> {
        let Taken { layer, mark } = taken;
        if self.find(mark.id).is_some() {
            return Err(AnnotError::IdInUse);
        }
        let l = self
            .layers
            .iter_mut()
            .find(|l| l.id == layer)
            .ok_or(AnnotError::NoSuchLayer)?;
        if l.marks.len() >= MAX_MARKS_PER_LAYER {
            return Err(AnnotError::LayerFull);
        }
        let at = l.marks.partition_point(|m| m.id < mark.id);
        let id = mark.id;
        l.marks.insert(at, mark);
        Ok(id)
    }

    /// Remove a mark of an assistant layer. A mark of the user's layer is refused: the assistant's
    /// tools use this one.
    pub fn remove_assistant(&mut self, id: MarkId) -> Result<Annotation, AnnotError> {
        match self.find(id) {
            None => Err(AnnotError::NoSuchMark),
            Some((l, _)) if l.author == Author::User => Err(AnnotError::NotAssistant),
            Some(_) => self.remove(id).ok_or(AnnotError::NoSuchMark),
        }
    }

    /// Show or hide a layer. Returns whether the layer exists.
    pub fn set_visible(&mut self, layer: LayerId, visible: bool) -> bool {
        match self.layers.iter_mut().find(|l| l.id == layer) {
            Some(l) => {
                l.visible = visible;
                true
            }
            None => false,
        }
    }

    /// Remove the assistant layer of a proposal that is no longer the draft, with its marks.
    /// Returns how many marks went. The user's marks and the assistant's own layer stay.
    pub fn retire_proposal(&mut self, proposal: &ProposalId) -> usize {
        let mut removed = 0;
        self.layers.retain(|l| {
            let gone = l.author
                == Author::Assistant {
                    proposal: Some(*proposal),
                };
            if gone {
                removed += l.marks.len();
            }
            !gone
        });
        removed
    }

    /// Look every mark up in `layout`. See [`Resolution`].
    pub fn resolve(&self, layout: &Layout) -> Resolution {
        resolve::resolve(self, layout)
    }

    /// Carry the marks across a read that replaced `before` with `after`: a re-read, or the
    /// readback after an apply. `before` is the layout the marks were drawn on.
    ///
    /// A read keeps page and folder keys, so only ids of identical items ([`ItemId::Anon`]), which
    /// a read numbers again, move here. Such an id goes to the item that matches it alone: the only
    /// item of its content in both layouts, or the only one on its page or folder page in both. A
    /// mark whose item has no such match becomes unbound: an orphan ([`Gone::Ambiguous`] or
    /// [`Gone::Item`]), never a mark on another copy. Then every unbound mark binds again if
    /// `after` matches all its signatures exactly once.
    ///
    /// Edits of the draft keep every id, so they need no call.
    pub fn follow(&mut self, before: &Layout, after: &Layout) {
        bind::follow(self, before, after);
    }

    /// Carry marks taken out of the set ([`Annotations::take`]) across the same read, by the
    /// rules of [`Annotations::follow`]: a mark that is put back later names the item it named, or
    /// is an orphan, never a mark on another copy.
    pub fn follow_taken<'a>(
        taken: impl IntoIterator<Item = &'a mut Taken>,
        before: &Layout,
        after: &Layout,
    ) {
        bind::follow_taken(taken, before, after);
    }

    /// The marks of the visible layers as the assistant or a chat sees them, within `limits`. See
    /// [`AnnotationContext`].
    pub fn context(&self, layout: &Layout, limits: &ContextLimits) -> AnnotationContext {
        context::build(self, layout, layout, limits)
    }

    /// As [`Annotations::context`], for marks drawn on `shown` and read against `layout`: an
    /// editor's draft over the phone's read. Places, orphans and item marks follow `layout`. The
    /// items a region or a stroke covers are those it covers on `shown`, where the person drew and
    /// sees it, named only when `layout` has them too.
    pub fn context_shown(
        &self,
        layout: &Layout,
        shown: &Layout,
        limits: &ContextLimits,
    ) -> AnnotationContext {
        context::build(self, layout, shown, limits)
    }

    /// The versioned stored form of the marks of `device`, as JSON (see [`ANNOTATIONS_VERSION`]).
    /// `layout` is the one the marks are bound to: each page and folder a mark names is written as
    /// its content signature in it. A target that is not in `layout` is written as lost, and its
    /// mark will not bind again.
    ///
    /// # Errors
    ///
    /// [`DiskError::TooLarge`] when the JSON is over [`MAX_JSON_BYTES`], the limit of the reader:
    /// the writer never makes a file its reader refuses. Keep the old file.
    pub fn to_json(&self, device: &Udid, layout: &Layout) -> Result<String, DiskError> {
        disk::to_json(self, device, layout)
    }

    /// Read the stored form of `device` and bind it to `layout`, a layout of the session that
    /// reads it. Fails closed: another phone, an unknown version, an unknown or repeated field, a
    /// value over a limit or an inconsistent id is an error, never a partial result. A mark that
    /// does not bind is kept, unbound (see the [module docs](self)).
    pub fn from_json(json: &str, device: &Udid, layout: &Layout) -> Result<Self, DiskError> {
        disk::from_json(json, device, layout)
    }

    pub(crate) fn from_parts(layers: Vec<Layer>, next_layer: u32, next_mark: u32) -> Self {
        Self {
            layers,
            next_layer,
            next_mark,
        }
    }

    pub(crate) fn counters(&self) -> (u32, u32) {
        (self.next_layer, self.next_mark)
    }
}

impl Layer {
    pub(crate) fn stored(
        id: LayerId,
        author: Author,
        visible: bool,
        marks: Vec<Annotation>,
    ) -> Self {
        Self {
            id,
            author,
            marks,
            visible,
        }
    }
}

impl LayerId {
    pub(crate) fn stored(n: u32) -> Self {
        Self(n)
    }
}

impl MarkId {
    pub(crate) fn stored(n: u32) -> Self {
        Self(n)
    }
}

#[cfg(test)]
mod proptests;
#[cfg(test)]
mod tests;
