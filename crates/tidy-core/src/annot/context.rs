//! The annotations as a chat or an MCP tool sees them (O§10): JSON, with each mark's meaning
//! worked out against the current layout.
//!
//! The form is stable:
//!
//! - The top level holds, in this order, `schema` ([`SCHEMA`]), `notice` ([`UNTRUSTED_NOTICE`]),
//!   `marks` and `orphans`. A new field goes at the end of its object and bumps `schema`.
//! - `marks` holds the marks of the visible layers whose target is in the layout: layer by layer,
//!   oldest first. `orphans` holds the marks whose target is gone, in the same order, with what
//!   is gone: a model must not treat them as live.
//! - A stroke is a bounding `rect` and the items it `covers`, never its points (O§10: token
//!   cost). A region is its `rect` and the items it covers. Where a page is locked the cover is
//!   unknown, and a mark says `"covers_known": false` instead of a list.
//! - Numbers are rounded to 1/100 of a cell. A field with no value is left out.
//! - `on` is `"dock"`, `"page N"` (1-based, in the page order of the layout) or `"folder K"` (the
//!   folder's key, the same number as in an id `@folder:K`). An item mark's `on` is where the item
//!   is now.
//!
//! Ids and notes are data (G17): they come from the phone or from a person, and sit in JSON string
//! fields, never in a sentence. A caller that gives the JSON to a model says so with `notice`.

use std::collections::HashMap;
use std::fmt;

use serde::Serialize;

use crate::change::UNTRUSTED_NOTICE;
use crate::id::PageKey;
use crate::layout::Layout;

use super::geom::{GridPt, GridRect};
use super::{
    Anchor, Annotation, AnnotationKind, Annotations, Author, Gone, Layer, Note, Resolution,
    Surface, Tone, item_text,
};

/// The version of this JSON form.
pub const SCHEMA: &str = "tidy.annotations/1";

/// The marks of the visible layers, worked out against one layout. Made by
/// [`Annotations::context`].
#[derive(Clone, PartialEq, Serialize)]
pub struct AnnotationContext {
    schema: &'static str,
    notice: &'static str,
    marks: Vec<ContextMark>,
    orphans: Vec<ContextOrphan>,
}

impl fmt::Debug for AnnotationContext {
    /// Counts only: the text of a mark is private text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnnotationContext")
            .field("marks", &self.marks.len())
            .field("orphans", &self.orphans.len())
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

    /// The compact JSON, in the stable field order.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("plain data serializes")
    }

    /// The same JSON, indented.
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
    target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rect: Option<ContextRect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    covers: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    covers_known: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<ContextPt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tone: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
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

fn kind_name(k: &AnnotationKind) -> &'static str {
    match k {
        AnnotationKind::Item { .. } => "item",
        AnnotationKind::Whole { .. } => "surface",
        AnnotationKind::Region { .. } => "region",
        AnnotationKind::Stroke(_) => "stroke",
        AnnotationKind::Arrow { .. } => "arrow",
        AnnotationKind::Text { .. } => "text",
    }
}

fn gone_name(g: Gone) -> &'static str {
    match g {
        Gone::Item => "item",
        Gone::Page => "page",
        Gone::Folder => "folder",
        Gone::Cell => "cell",
    }
}

fn note(n: Option<&Note>) -> Option<String> {
    n.map(|n| n.as_str().to_owned())
}

/// The words for a surface of the layout.
struct Words {
    pages: HashMap<PageKey, usize>,
    cols: u8,
    dock_slots: u8,
}

impl Words {
    fn surface(&self, s: Surface) -> String {
        match s {
            Surface::Dock => "dock".to_owned(),
            Surface::Page(k) => match self.pages.get(&k) {
                Some(n) => format!("page {}", n + 1),
                None => format!("page key {}", k.get()),
            },
            Surface::Folder(k) => format!("folder {}", k.get()),
        }
    }

    fn anchor(&self, a: &Anchor) -> String {
        match a {
            Anchor::Item(id) => item_text(id),
            Anchor::Cell { on, cell } => {
                let cols = match on {
                    Surface::Dock => self.dock_slots,
                    // A folder's columns are not in the words: the row and column are in its own
                    // geometry. A folder cell is named by its number.
                    Surface::Folder(_) => 0,
                    Surface::Page(_) => self.cols,
                };
                let at = cell.get();
                match (at.checked_div(cols), at.checked_rem(cols)) {
                    (Some(row), Some(col)) => format!("{} r{row}c{col}", self.surface(*on)),
                    _ => format!("{} cell {at}", self.surface(*on)),
                }
            }
            Anchor::Point { on, at } => {
                format!("{} at {},{}", self.surface(*on), r2(at.x()), r2(at.y()))
            }
        }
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
        kind: kind_name(m.kind()),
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
    }
}

fn live(
    words: &Words,
    layer: &Layer,
    mark: &Annotation,
    at: Surface,
    covers: Option<&[crate::ItemId]>,
) -> ContextMark {
    let mut out = empty_mark(layer, mark);
    let list = |cover: Option<&[crate::ItemId]>| {
        cover.map(|ids| ids.iter().map(item_text).collect::<Vec<_>>())
    };
    out.on = Some(words.surface(at));
    match mark.kind() {
        AnnotationKind::Item {
            item,
            note: n,
            tone: t,
        } => {
            out.target = Some(item_text(item));
            out.tone = Some(tone(*t));
            out.note = note(n.as_ref());
        }
        AnnotationKind::Whole {
            note: n, tone: t, ..
        } => {
            out.tone = Some(tone(*t));
            out.note = note(n.as_ref());
        }
        AnnotationKind::Region {
            rect: r,
            note: n,
            tone: t,
            ..
        } => {
            out.rect = Some(rect(*r));
            out.tone = Some(tone(*t));
            out.note = note(n.as_ref());
            out.covers = list(covers);
            out.covers_known = covers.is_none().then_some(false);
        }
        AnnotationKind::Stroke(s) => {
            out.rect = GridRect::bounds(s.points()).map(rect);
            out.closed = Some(s.closed());
            out.note = note(s.note());
            out.covers = list(covers);
            out.covers_known = covers.is_none().then_some(false);
        }
        AnnotationKind::Arrow {
            from, to, note: n, ..
        } => {
            out.from = Some(words.anchor(from));
            out.to = Some(words.anchor(to));
            out.note = note(n.as_ref());
        }
        AnnotationKind::Text { at: p, text, .. } => {
            out.at = Some(point(*p));
            out.text = Some(text.as_str().to_owned());
        }
    }
    out
}

pub(super) fn build(a: &Annotations, layout: &Layout) -> AnnotationContext {
    let res: Resolution = a.resolve(layout);
    let lives: HashMap<_, _> = res.live().iter().map(|r| (r.mark(), r)).collect();
    let orphans: HashMap<_, _> = res.orphans().iter().map(|o| (o.mark(), o)).collect();
    let words = Words {
        pages: layout
            .pages()
            .iter()
            .enumerate()
            .map(|(i, p)| (p.key(), i))
            .collect(),
        cols: layout.grid().cols,
        dock_slots: layout.grid().dock_slots,
    };
    let mut marks = Vec::new();
    let mut gone = Vec::new();
    for l in a.layers().iter().filter(|l| l.visible()) {
        for m in l.marks() {
            if let Some(r) = lives.get(&m.id()) {
                marks.push(live(&words, l, m, r.at(), r.covers()));
            } else if let Some(o) = orphans.get(&m.id()) {
                gone.push(ContextOrphan {
                    mark: m.id().to_string(),
                    layer: layer_name(l),
                    proposal: proposal(l),
                    kind: kind_name(m.kind()),
                    gone: gone_name(o.gone()),
                });
            }
        }
    }
    AnnotationContext {
        schema: SCHEMA,
        notice: UNTRUSTED_NOTICE,
        marks,
        orphans: gone,
    }
}
