//! The annotations as a chat or an MCP tool sees them (O§10): JSON, with each mark's meaning
//! worked out against the current layout, within a byte budget.
//!
//! The form is stable:
//!
//! - The top level holds, in this order, `schema` ([`SCHEMA`]), `notice` ([`UNTRUSTED_NOTICE`]),
//!   `marks`, `orphans` and `omitted`. A new field goes at the end of its object and bumps
//!   `schema`.
//! - `marks` holds the marks of the visible layers whose target is in the layout: layer by layer,
//!   oldest first. `orphans` holds the marks whose target is gone, in the same order, with what
//!   is gone: a model must not treat them as live.
//! - `omitted` counts the marks in scope that are left out: over the byte budget, or naming an
//!   item whose reference is longer than [`MAX_CONTEXT_ID_BYTES`] (a reference is never cut: a cut
//!   one could name another item). A mark is left out whole, never in part.
//! - A stroke is a bounding `rect` and the items it `covers`, never its points (O§10: token
//!   cost). A region is its `rect` and the items it covers. Where a page is locked the cover is
//!   unknown, and a mark says `"covers_known": false` instead of a list.
//! - An item is its [`ItemRef`]: the text `read_layout` prints (O§9), scoped to this layout.
//! - An arrow end is an object: `{"item": REF}`, `{"on": ON, "cell": N, "row": R, "col": C}` or
//!   `{"on": ON, "at": {"x": X, "y": Y}}`.
//! - Numbers are rounded to 1/100 of a cell. A field with no value is left out.
//! - `on` is `"dock"`, `"page N"` (1-based, in the page order of the layout), `"folder:K"` (the
//!   folder's reference) for a folder's first page, or `"folder:K page P"` (1-based) for another.
//!   An item mark's `on` is where the item is now.
//! - A note or a text longer than [`MAX_CONTEXT_NOTE_BYTES`] is cut at a character boundary, and
//!   its mark says `"cut": true`.
//!
//! Ids and notes are data (G17): they come from the phone or from a person, and sit in JSON string
//! fields, never in a sentence. A caller that gives the JSON to a model says so with `notice`.

use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;

use crate::change::UNTRUSTED_NOTICE;
use crate::id::{ItemId, PageKey};
use crate::layout::Layout;

use super::geom::{GridPt, GridRect, folder_dims};
use super::resolve::items;
use super::{
    Anchor, Annotation, AnnotationKind, Annotations, Author, Gone, ItemRef, Layer, MarkId, Note,
    Resolution, Surface, Tone,
};

/// The version of this JSON form.
pub const SCHEMA: &str = "tidy.annotations/2";

/// The budget of [`ContextLimits::default`], in bytes of compact JSON.
pub const DEFAULT_CONTEXT_BYTES: usize = 64 * 1024;

/// The smallest budget. The top-level fields fit in it, so a smaller one counts as this.
pub const MIN_CONTEXT_BYTES: usize = 1024;

/// Longest item reference in the context, in bytes. A mark that names a longer one is omitted.
pub const MAX_CONTEXT_ID_BYTES: usize = 256;

/// Longest note or text in the context, in bytes. A longer one is cut.
pub const MAX_CONTEXT_NOTE_BYTES: usize = 256;

/// Which marks the context holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextScope {
    /// Every mark of the visible layers, orphans included.
    All,
    /// The live marks on one surface (the page on screen, say): those resolved on it, and the
    /// arrows with an end on it. No orphans.
    Surface(Surface),
    /// These marks (a selection), live or orphaned, if their layer is visible.
    Marks(Vec<MarkId>),
}

/// The budget and the scope of a context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextLimits {
    /// Most bytes of [`AnnotationContext::to_json`]; at least [`MIN_CONTEXT_BYTES`].
    pub max_bytes: usize,
    pub scope: ContextScope,
}

impl Default for ContextLimits {
    /// Every mark, in [`DEFAULT_CONTEXT_BYTES`].
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_CONTEXT_BYTES,
            scope: ContextScope::All,
        }
    }
}

/// The marks of the visible layers, worked out against one layout. Made by
/// [`Annotations::context`].
#[derive(Clone, PartialEq, Serialize)]
pub struct AnnotationContext {
    schema: &'static str,
    notice: &'static str,
    marks: Vec<ContextMark>,
    orphans: Vec<ContextOrphan>,
    omitted: usize,
}

impl fmt::Debug for AnnotationContext {
    /// Counts only: the text of a mark is private text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnnotationContext")
            .field("marks", &self.marks.len())
            .field("orphans", &self.orphans.len())
            .field("omitted", &self.omitted)
            .finish_non_exhaustive()
    }
}

impl AnnotationContext {
    /// How many live marks.
    pub fn marks(&self) -> usize {
        self.marks.len()
    }

    /// How many orphans.
    pub fn orphans(&self) -> usize {
        self.orphans.len()
    }

    /// How many marks in scope are left out.
    pub fn omitted(&self) -> usize {
        self.omitted
    }

    /// The compact JSON, in the stable field order, within the budget.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("plain data serializes")
    }

    /// The same JSON, indented. The indent is not in the budget.
    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect("plain data serializes")
    }
}

#[derive(Clone, PartialEq, Serialize)]
struct ContextRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[derive(Clone, PartialEq, Serialize)]
struct ContextPt {
    x: f64,
    y: f64,
}

/// One end of an arrow.
#[derive(Clone, PartialEq, Serialize)]
struct ContextEnd {
    #[serde(skip_serializing_if = "Option::is_none")]
    item: Option<ItemRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    on: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cell: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    row: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    col: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<ContextPt>,
}

#[derive(Clone, PartialEq, Serialize)]
struct ContextMark {
    mark: String,
    layer: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    proposal: Option<String>,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    on: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<ItemRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rect: Option<ContextRect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    covers: Option<Vec<ItemRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    covers_known: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<ContextEnd>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<ContextEnd>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<ContextPt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tone: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cut: Option<bool>,
}

#[derive(Clone, PartialEq, Serialize)]
struct ContextOrphan {
    mark: String,
    layer: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    proposal: Option<String>,
    kind: &'static str,
    gone: &'static str,
}

/// Round to 1/100: the same number prints the same on every platform.
fn r2(v: f32) -> f64 {
    (f64::from(v) * 100.0).round() / 100.0
}

fn rect(r: GridRect) -> ContextRect {
    ContextRect {
        x: r2(r.x()),
        y: r2(r.y()),
        w: r2(r.w()),
        h: r2(r.h()),
    }
}

fn point(p: GridPt) -> ContextPt {
    ContextPt {
        x: r2(p.x()),
        y: r2(p.y()),
    }
}

fn tone(t: Tone) -> &'static str {
    match t {
        Tone::Note => "note",
        Tone::Keep => "keep",
        Tone::Move => "move",
        Tone::Remove => "remove",
    }
}

fn gone_name(g: Gone) -> &'static str {
    match g {
        Gone::Item => "item",
        Gone::Page => "page",
        Gone::Folder => "folder",
        Gone::Outside => "outside",
        Gone::Ambiguous => "ambiguous",
    }
}

/// A reference that fits the context, or `None`.
fn item_ref(id: &ItemId) -> Option<ItemRef> {
    let r = ItemRef::of(id);
    (r.as_str().len() <= MAX_CONTEXT_ID_BYTES).then_some(r)
}

/// The text cut to [`MAX_CONTEXT_NOTE_BYTES`] at a character boundary, and whether it was cut.
fn cut(text: &str) -> (String, bool) {
    if text.len() <= MAX_CONTEXT_NOTE_BYTES {
        return (text.to_owned(), false);
    }
    let mut end = MAX_CONTEXT_NOTE_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

/// The words for a surface of the layout.
struct Words {
    pages: BTreeMap<PageKey, usize>,
    cols: u8,
    dock_slots: u8,
    folder_cols: Option<u8>,
}

impl Words {
    fn surface(&self, s: Surface) -> String {
        match s {
            Surface::Dock => "dock".to_owned(),
            Surface::Page(k) => match self.pages.get(&k) {
                Some(n) => format!("page {}", n + 1),
                None => format!("page key {}", k.get()),
            },
            Surface::Folder { folder, page: 0 } => format!("folder:{}", folder.get()),
            Surface::Folder { folder, page } => {
                format!("folder:{} page {}", folder.get(), u32::from(page) + 1)
            }
        }
    }

    /// The end, or `None` when it names an item whose reference is too long.
    fn end(&self, a: &Anchor) -> Option<ContextEnd> {
        let mut out = ContextEnd {
            item: None,
            on: None,
            cell: None,
            row: None,
            col: None,
            at: None,
        };
        match a {
            Anchor::Item(id) => out.item = Some(item_ref(id)?),
            Anchor::Cell { on, cell } => {
                let cols = match on {
                    Surface::Dock => Some(self.dock_slots),
                    Surface::Page(_) => Some(self.cols),
                    Surface::Folder { .. } => self.folder_cols,
                };
                let at = cell.get();
                out.on = Some(self.surface(*on));
                out.cell = Some(at);
                if let Some(cols) = cols.filter(|c| *c > 0) {
                    out.row = Some(at / cols);
                    out.col = Some(at % cols);
                }
            }
            Anchor::Point { on, at } => {
                out.on = Some(self.surface(*on));
                out.at = Some(point(*at));
            }
        }
        Some(out)
    }
}

fn layer_name(l: &Layer) -> &'static str {
    match l.author() {
        Author::User => "user",
        Author::Assistant { .. } => "assistant",
    }
}

fn proposal(l: &Layer) -> Option<String> {
    match l.author() {
        Author::Assistant {
            proposal: Some(p), ..
        } => Some(p.to_hex()),
        _ => None,
    }
}

fn empty_mark(l: &Layer, m: &Annotation) -> ContextMark {
    ContextMark {
        mark: m.id().to_string(),
        layer: layer_name(l),
        proposal: proposal(l),
        kind: m.kind_name(),
        on: None,
        target: None,
        rect: None,
        closed: None,
        covers: None,
        covers_known: None,
        from: None,
        to: None,
        at: None,
        tone: None,
        note: None,
        text: None,
        cut: None,
    }
}

impl ContextMark {
    fn note(&mut self, n: Option<&Note>) {
        if let Some(n) = n {
            let (text, was_cut) = cut(n.as_str());
            self.note = Some(text);
            self.cut = was_cut.then_some(true).or(self.cut);
        }
    }
}

/// The mark as the context shows it, or `None` when it names an item whose reference is too long.
fn live(
    words: &Words,
    layer: &Layer,
    mark: &Annotation,
    kind: &AnnotationKind,
    at: Surface,
    covers: Option<&[ItemId]>,
) -> Option<ContextMark> {
    let mut out = empty_mark(layer, mark);
    let list = |cover: Option<&[ItemId]>| -> Option<Option<Vec<ItemRef>>> {
        match cover {
            None => Some(None),
            Some(ids) => ids
                .iter()
                .map(item_ref)
                .collect::<Option<Vec<_>>>()
                .map(Some),
        }
    };
    out.on = Some(words.surface(at));
    match kind {
        AnnotationKind::Item {
            item,
            note: n,
            tone: t,
        } => {
            out.target = Some(item_ref(item)?);
            out.tone = Some(tone(*t));
            out.note(n.as_ref());
        }
        AnnotationKind::Whole {
            note: n, tone: t, ..
        } => {
            out.tone = Some(tone(*t));
            out.note(n.as_ref());
        }
        AnnotationKind::Region {
            rect: r,
            note: n,
            tone: t,
            ..
        } => {
            out.rect = Some(rect(*r));
            out.tone = Some(tone(*t));
            out.note(n.as_ref());
            out.covers = list(covers)?;
            out.covers_known = covers.is_none().then_some(false);
        }
        AnnotationKind::Stroke(s) => {
            out.rect = GridRect::bounds(s.points()).map(rect);
            out.closed = Some(s.closed());
            out.note(s.note());
            out.covers = list(covers)?;
            out.covers_known = covers.is_none().then_some(false);
        }
        AnnotationKind::Arrow {
            from, to, note: n, ..
        } => {
            out.from = Some(words.end(from)?);
            out.to = Some(words.end(to)?);
            out.note(n.as_ref());
        }
        AnnotationKind::Text { at: p, text, .. } => {
            out.at = Some(point(*p));
            let (text, was_cut) = cut(text.as_str());
            out.text = Some(text);
            out.cut = was_cut.then_some(true);
        }
    }
    Some(out)
}

/// The surfaces of a live mark's ends: where it resolved, and an arrow's other end.
fn touches(
    kind: &AnnotationKind,
    at: Surface,
    item_at: &BTreeMap<ItemId, Surface>,
) -> [Surface; 2] {
    let end = |a: &Anchor| match a {
        Anchor::Item(id) => item_at.get(id).copied(),
        Anchor::Cell { on, .. } | Anchor::Point { on, .. } => Some(*on),
    };
    match kind {
        AnnotationKind::Arrow { to, .. } => [at, end(to).unwrap_or(at)],
        _ => [at, at],
    }
}

/// Entries that fit the budget, and how many did not.
struct Budget {
    left: usize,
    omitted: usize,
}

impl Budget {
    fn take<T: Serialize>(&mut self, entry: Option<T>, into: &mut Vec<T>) {
        let Some(entry) = entry else {
            self.omitted += 1;
            return;
        };
        // One byte more for the comma.
        let size = serde_json::to_string(&entry)
            .expect("plain data serializes")
            .len()
            + 1;
        if size <= self.left {
            self.left -= size;
            into.push(entry);
        } else {
            self.omitted += 1;
        }
    }
}

/// The context of `a` on `layout`, with the covers of the marks drawn on `shown` (see
/// [`Annotations::context_shown`]).
pub(super) fn build(
    a: &Annotations,
    layout: &Layout,
    shown: &Layout,
    limits: &ContextLimits,
) -> AnnotationContext {
    let res: Resolution = a.resolve(layout);
    let lives: BTreeMap<_, _> = res.live().iter().map(|r| (r.mark(), r)).collect();
    let orphans: BTreeMap<_, _> = res.orphans().iter().map(|o| (o.mark(), o)).collect();
    let item_at: BTreeMap<ItemId, Surface> = items(layout).into_iter().collect();
    let drawn = (!std::ptr::eq(layout, shown)).then(|| a.resolve(shown));
    let shown_covers: BTreeMap<MarkId, Option<Vec<ItemId>>> = drawn
        .iter()
        .flat_map(Resolution::live)
        .map(|r| {
            let known = r.covers().map(|ids| {
                ids.iter()
                    .filter(|id| item_at.contains_key(*id))
                    .cloned()
                    .collect()
            });
            (r.mark(), known)
        })
        .collect();
    let words = Words {
        pages: layout
            .pages()
            .iter()
            .enumerate()
            .map(|(i, p)| (p.key(), i))
            .collect(),
        cols: layout.grid().cols,
        dock_slots: layout.grid().dock_slots,
        folder_cols: folder_dims(layout.grid()).map(|(c, _)| c),
    };
    let mut out = AnnotationContext {
        schema: SCHEMA,
        notice: UNTRUSTED_NOTICE,
        marks: Vec::new(),
        orphans: Vec::new(),
        // The widest count, so the envelope is measured at its largest.
        omitted: usize::MAX,
    };
    let envelope = out.to_json().len();
    let mut budget = Budget {
        left: limits
            .max_bytes
            .max(MIN_CONTEXT_BYTES)
            .saturating_sub(envelope),
        omitted: 0,
    };
    let picked = |m: MarkId| match &limits.scope {
        ContextScope::Marks(ids) => ids.contains(&m),
        _ => true,
    };
    let mut gone = Vec::new();
    for l in a.layers().iter().filter(|l| l.visible()) {
        for m in l.marks().iter().filter(|m| picked(m.id())) {
            if let (Some(r), Some(kind)) = (lives.get(&m.id()), m.kind()) {
                if let ContextScope::Surface(s) = limits.scope
                    && !touches(kind, r.at(), &item_at).contains(&s)
                {
                    continue;
                }
                let covers = shown_covers
                    .get(&m.id())
                    .map_or(r.covers(), Option::as_deref);
                let entry = live(&words, l, m, kind, r.at(), covers);
                budget.take(entry, &mut out.marks);
            } else if let Some(o) = orphans.get(&m.id()) {
                if matches!(limits.scope, ContextScope::Surface(_)) {
                    continue;
                }
                gone.push(ContextOrphan {
                    mark: m.id().to_string(),
                    layer: layer_name(l),
                    proposal: proposal(l),
                    kind: m.kind_name(),
                    gone: gone_name(o.gone()),
                });
            }
        }
    }
    for o in gone {
        budget.take(Some(o), &mut out.orphans);
    }
    out.omitted = budget.omitted;
    out
}
