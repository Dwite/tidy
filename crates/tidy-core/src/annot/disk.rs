//! The stored form of [`Annotations`]: versioned JSON that fails closed.
//!
//! One document holds `version`, the two id counters, and the layers with their marks. The reader
//! looks at `version` first: any version but [`ANNOTATIONS_VERSION`] is [`DiskError::UnknownVersion`]
//! and nothing else is read. Then it refuses a field it does not know, a number outside its range,
//! a value over a limit of this module, and an id rule that does not hold (see [`from_doc`]). It
//! never returns a document with a mark left out or changed to fit.
//!
//! Key and id text: [`ItemId`](crate::ItemId) is written by `item_text` (a display id as it is, any
//! other kind with a leading `@`). A surface is `dock`, `page:N` or `folder:N`.
//!
//! Page and folder keys are numbers a session hands out (O§2.1). A document keeps them as they
//! were, and a new session's numbers need not match (see the [module docs](super)).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::device::Detail;
use crate::id::{Cell, FolderKey, PageKey};

use super::geom::{GridPt, GridRect};
use super::stroke::Stroke;
use super::{
    Anchor, Annotation, AnnotationKind, Annotations, Author, Layer, LayerId, MAX_LAYERS,
    MAX_MARKS_PER_LAYER, MarkId, Note, ProposalId, Surface, Tone, item_text, parse_item,
};

/// The version this build writes and reads.
pub const ANNOTATIONS_VERSION: u32 = 1;

/// Largest stored document [`Annotations::from_json`] reads, in bytes. A full set of layers (16
/// layers of 256 marks, each with 128 points and a note of 1 KiB) is about 13 MB, so only a
/// document that was not written by this module is over it. The reader parses the whole text
/// before it checks the version, so the cap bounds that work. The serde `Deserialize` impl has no
/// cap of its own: its caller bounds the input.
pub const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;

/// Why a stored form cannot be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DiskError {
    #[error("the stored annotations are {0} bytes, over the limit of {MAX_JSON_BYTES}")]
    TooLarge(usize),
    /// Not JSON, or not the document shape. The parser's text may hold the user's text, so it is a
    /// [`Detail`] and hidden.
    #[error("the stored annotations are not a valid document: {0:?}")]
    Malformed(Detail),
    /// The document has another version. A newer one may mean something this build would drop.
    #[error(
        "the stored annotations have version {0}, this build reads version {ANNOTATIONS_VERSION}"
    )]
    UnknownVersion(u64),
    /// The shape is right, a value or an id rule is not. The text is fixed.
    #[error("the stored annotations break a rule: {0}")]
    Invalid(&'static str),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Doc {
    version: u32,
    next_layer: u32,
    next_mark: u32,
    layers: Vec<DocLayer>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocLayer {
    id: u32,
    author: DocAuthor,
    visible: bool,
    marks: Vec<DocMark>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "who", rename_all = "snake_case", deny_unknown_fields)]
enum DocAuthor {
    User,
    Assistant {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum DocMark {
    Item {
        id: u32,
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        tone: Tone,
    },
    Whole {
        id: u32,
        on: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        tone: Tone,
    },
    Region {
        id: u32,
        on: String,
        rect: [f32; 4],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        tone: Tone,
    },
    Stroke {
        id: u32,
        on: String,
        points: Vec<[f32; 2]>,
        width: f32,
        closed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Arrow {
        id: u32,
        from: DocAnchor,
        to: DocAnchor,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Text {
        id: u32,
        on: String,
        at: [f32; 2],
        text: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "anchor", rename_all = "snake_case", deny_unknown_fields)]
enum DocAnchor {
    Item { item: String },
    Cell { on: String, cell: u8 },
    Point { on: String, at: [f32; 2] },
}

fn surface_text(s: Surface) -> String {
    match s {
        Surface::Dock => "dock".to_owned(),
        Surface::Page(k) => format!("page:{}", k.get()),
        Surface::Folder(k) => format!("folder:{}", k.get()),
    }
}

fn parse_surface(s: &str) -> Result<Surface, DiskError> {
    const BAD: DiskError = DiskError::Invalid("a surface is dock, page:N or folder:N");
    if s == "dock" {
        return Ok(Surface::Dock);
    }
    let (kind, n) = s.split_once(':').ok_or(BAD)?;
    let n: u32 = n.parse().map_err(|_| BAD)?;
    match kind {
        "page" => PageKey::from_stored(n).map(Surface::Page).ok_or(BAD),
        "folder" => FolderKey::from_stored(n).map(Surface::Folder).ok_or(BAD),
        _ => Err(BAD),
    }
}

fn pt(p: [f32; 2]) -> Result<GridPt, DiskError> {
    GridPt::new(p[0], p[1]).map_err(|_| DiskError::Invalid("a coordinate is out of range"))
}

fn note(n: Option<String>) -> Result<Option<Note>, DiskError> {
    n.map(|t| Note::new(&t).map_err(|_| DiskError::Invalid("a note is too long")))
        .transpose()
}

fn doc_note(n: Option<&Note>) -> Option<String> {
    n.map(|n| n.as_str().to_owned())
}

fn doc_pt(p: GridPt) -> [f32; 2] {
    [p.x(), p.y()]
}

fn doc_anchor(a: &Anchor) -> DocAnchor {
    match a {
        Anchor::Item(id) => DocAnchor::Item {
            item: item_text(id),
        },
        Anchor::Cell { on, cell } => DocAnchor::Cell {
            on: surface_text(*on),
            cell: cell.get(),
        },
        Anchor::Point { on, at } => DocAnchor::Point {
            on: surface_text(*on),
            at: doc_pt(*at),
        },
    }
}

fn anchor(a: DocAnchor) -> Result<Anchor, DiskError> {
    Ok(match a {
        DocAnchor::Item { item } => {
            Anchor::Item(parse_item(&item).ok_or(DiskError::Invalid("an item id does not parse"))?)
        }
        DocAnchor::Cell { on, cell } => Anchor::Cell {
            on: parse_surface(&on)?,
            cell: Cell::new(cell).ok_or(DiskError::Invalid("a cell is over 31"))?,
        },
        DocAnchor::Point { on, at } => Anchor::Point {
            on: parse_surface(&on)?,
            at: pt(at)?,
        },
    })
}

fn doc_mark(m: &Annotation) -> DocMark {
    let id = m.id().get();
    match m.kind() {
        AnnotationKind::Item { item, note, tone } => DocMark::Item {
            id,
            item: item_text(item),
            note: doc_note(note.as_ref()),
            tone: *tone,
        },
        AnnotationKind::Whole { on, note, tone } => DocMark::Whole {
            id,
            on: surface_text(*on),
            note: doc_note(note.as_ref()),
            tone: *tone,
        },
        AnnotationKind::Region {
            on,
            rect,
            note,
            tone,
        } => DocMark::Region {
            id,
            on: surface_text(*on),
            rect: [rect.x(), rect.y(), rect.w(), rect.h()],
            note: doc_note(note.as_ref()),
            tone: *tone,
        },
        AnnotationKind::Stroke(s) => DocMark::Stroke {
            id,
            on: surface_text(s.on()),
            points: s.points().iter().map(|p| doc_pt(*p)).collect(),
            width: s.width(),
            closed: s.closed(),
            note: doc_note(s.note()),
        },
        AnnotationKind::Arrow { from, to, note } => DocMark::Arrow {
            id,
            from: doc_anchor(from),
            to: doc_anchor(to),
            note: doc_note(note.as_ref()),
        },
        AnnotationKind::Text { on, at, text } => DocMark::Text {
            id,
            on: surface_text(*on),
            at: doc_pt(*at),
            text: text.as_str().to_owned(),
        },
    }
}

fn mark(m: DocMark) -> Result<(u32, AnnotationKind), DiskError> {
    Ok(match m {
        DocMark::Item {
            id,
            item,
            note: n,
            tone,
        } => (
            id,
            AnnotationKind::Item {
                item: parse_item(&item).ok_or(DiskError::Invalid("an item id does not parse"))?,
                note: note(n)?,
                tone,
            },
        ),
        DocMark::Whole {
            id,
            on,
            note: n,
            tone,
        } => (
            id,
            AnnotationKind::Whole {
                on: parse_surface(&on)?,
                note: note(n)?,
                tone,
            },
        ),
        DocMark::Region {
            id,
            on,
            rect: r,
            note: n,
            tone,
        } => (
            id,
            AnnotationKind::Region {
                on: parse_surface(&on)?,
                rect: GridRect::new(r[0], r[1], r[2], r[3])
                    .map_err(|_| DiskError::Invalid("a rectangle is out of range"))?,
                note: note(n)?,
                tone,
            },
        ),
        DocMark::Stroke {
            id,
            on,
            points,
            width,
            closed,
            note: n,
        } => {
            let points = points.into_iter().map(pt).collect::<Result<Vec<_>, _>>()?;
            let stroke = Stroke::stored(parse_surface(&on)?, points, width, closed, note(n)?)
                .map_err(|_| {
                    DiskError::Invalid("a stroke has no points, too many, or a bad width")
                })?;
            (id, AnnotationKind::Stroke(stroke))
        }
        DocMark::Arrow {
            id,
            from,
            to,
            note: n,
        } => (
            id,
            AnnotationKind::Arrow {
                from: anchor(from)?,
                to: anchor(to)?,
                note: note(n)?,
            },
        ),
        DocMark::Text { id, on, at, text } => (
            id,
            AnnotationKind::Text {
                on: parse_surface(&on)?,
                at: pt(at)?,
                text: Note::new(&text).map_err(|_| DiskError::Invalid("a text is too long"))?,
            },
        ),
    })
}

fn to_doc(a: &Annotations) -> Doc {
    let (next_layer, next_mark) = a.counters();
    Doc {
        version: ANNOTATIONS_VERSION,
        next_layer,
        next_mark,
        layers: a
            .layers()
            .iter()
            .map(|l| DocLayer {
                id: l.id().get(),
                author: match l.author() {
                    Author::User => DocAuthor::User,
                    Author::Assistant { proposal } => DocAuthor::Assistant {
                        proposal: proposal.map(ProposalId::to_hex),
                    },
                },
                visible: l.visible(),
                marks: l.marks().iter().map(doc_mark).collect(),
            })
            .collect(),
    }
}

/// The checks, in order:
///
/// - at most [`MAX_LAYERS`] layers; the first is the user's with id 1 and the second the
///   assistant's own with id 2 and no proposal;
/// - layer ids are unique and below `next_layer`; mark ids are unique over all layers, from 1, and
///   below `next_mark`; a proposal has one layer;
/// - at most [`MAX_MARKS_PER_LAYER`] marks in a layer;
/// - every mark is valid as a new one would be (see [`Note::new`], [`Stroke::stored`],
///   [`GridPt::new`], [`GridRect::new`]).
fn from_doc(d: Doc) -> Result<Annotations, DiskError> {
    if d.version != ANNOTATIONS_VERSION {
        return Err(DiskError::UnknownVersion(u64::from(d.version)));
    }
    if d.layers.len() > MAX_LAYERS {
        return Err(DiskError::Invalid("too many layers"));
    }
    let base_ok = matches!(
        d.layers.as_slice(),
        [
            DocLayer {
                id: 1,
                author: DocAuthor::User,
                ..
            },
            DocLayer {
                id: 2,
                author: DocAuthor::Assistant { proposal: None },
                ..
            },
            ..
        ]
    );
    if !base_ok {
        return Err(DiskError::Invalid(
            "the first two layers are the user's (id 1) and the assistant's (id 2)",
        ));
    }
    let mut layer_ids = HashSet::new();
    let mut mark_ids = HashSet::new();
    let mut proposals = HashSet::new();
    let mut layers = Vec::with_capacity(d.layers.len());
    for l in d.layers {
        if l.id == 0 || l.id >= d.next_layer || !layer_ids.insert(l.id) {
            return Err(DiskError::Invalid(
                "a layer id repeats, is 0, or is not below the counter",
            ));
        }
        if l.marks.len() > MAX_MARKS_PER_LAYER {
            return Err(DiskError::Invalid("a layer holds too many marks"));
        }
        let author = match l.author {
            DocAuthor::User => Author::User,
            DocAuthor::Assistant { proposal } => {
                let proposal = proposal
                    .map(|h| {
                        ProposalId::from_hex(&h)
                            .ok_or(DiskError::Invalid("a proposal id is not 64 hex digits"))
                    })
                    .transpose()?;
                if proposal.is_some_and(|p| !proposals.insert(p)) {
                    return Err(DiskError::Invalid("two layers share a proposal"));
                }
                Author::Assistant { proposal }
            }
        };
        let mut marks = Vec::with_capacity(l.marks.len());
        for m in l.marks {
            let (id, kind) = mark(m)?;
            if id == 0 || id >= d.next_mark || !mark_ids.insert(id) {
                return Err(DiskError::Invalid(
                    "a mark id repeats, is 0, or is not below the counter",
                ));
            }
            marks.push(Annotation::stored(MarkId::stored(id), kind));
        }
        layers.push(Layer::stored(
            LayerId::stored(l.id),
            author,
            l.visible,
            marks,
        ));
    }
    Ok(Annotations::from_parts(layers, d.next_layer, d.next_mark))
}

pub(super) fn to_json(a: &Annotations) -> String {
    serde_json::to_string(&to_doc(a)).expect("plain data serializes")
}

fn from_value(v: serde_json::Value) -> Result<Annotations, DiskError> {
    let version = v
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| DiskError::Malformed(Detail::new("no version")))?;
    if version != u64::from(ANNOTATIONS_VERSION) {
        return Err(DiskError::UnknownVersion(version));
    }
    let doc: Doc =
        serde_json::from_value(v).map_err(|e| DiskError::Malformed(Detail::new(e.to_string())))?;
    from_doc(doc)
}

pub(super) fn from_json(json: &str) -> Result<Annotations, DiskError> {
    if json.len() > MAX_JSON_BYTES {
        return Err(DiskError::TooLarge(json.len()));
    }
    let v =
        serde_json::from_str(json).map_err(|e| DiskError::Malformed(Detail::new(e.to_string())))?;
    from_value(v)
}

impl Serialize for Annotations {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        to_doc(self).serialize(s)
    }
}

impl<'de> Deserialize<'de> for Annotations {
    /// Through the same checks as [`Annotations::from_json`]. The format must be self-describing
    /// (JSON is): the version is read before the rest.
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        from_value(v).map_err(serde::de::Error::custom)
    }
}
