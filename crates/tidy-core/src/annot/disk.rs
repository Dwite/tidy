//! The stored form of [`Annotations`]: versioned JSON that fails closed.
//!
//! One document holds `version`, `device`, the two id counters, and the layers with their marks.
//! The reader looks at `version` first: any version but [`ANNOTATIONS_VERSION`] is
//! [`DiskError::UnknownVersion`] and nothing else is read. Then it refuses another phone's document,
//! a field it does not know, a field that repeats, a number outside its range, a value over a
//! limit of this module, and an id rule that does not hold (see [`from_doc`]). It never returns a
//! document with a mark left out or changed to fit.
//!
//! No session key is stored. A reference is typed:
//!
//! - a surface: `{"type":"dock"}`, `{"type":"page","sig":S}` or
//!   `{"type":"folder","sig":S,"page":N}` (folder page `N` from 0);
//! - an item: `{"type":"display","id":D}`, `{"type":"folder","sig":S}` or
//!   `{"type":"anon","base":B,"alone":A,"in":SURFACE}`;
//!
//! where `S` is the content signature of the page or folder (64 hex digits, see `bind`) or `null`
//! when the target was not in the layout the marks were written from: such a mark never binds
//! again. `B` is the 24 hex digits of the content part of an [`AnonId`](crate::AnonId), and `in` is
//! `null` when the item was not in that layout.
//!
//! `device` is a digest of the phone's UDID, not the UDID: the file names no phone.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::device::{Detail, Udid};
use crate::id::{AnonId, Cell, DisplayId, ItemId};
use crate::journal::{hex, hex32};
use crate::layout::Layout;

use super::bind::{Index, Unbound};
use super::geom::{GridPt, GridRect};
use super::resolve::Gone;
use super::stroke::Stroke;
use super::{
    Anchor, Annotation, AnnotationKind, Annotations, Author, Body, Layer, LayerId, MAX_LAYERS,
    MAX_MARKS_PER_LAYER, MarkId, Note, ProposalId, Surface, Tone, hex_bytes,
};

/// The version this build writes and reads.
pub const ANNOTATIONS_VERSION: u32 = 2;

/// Largest stored document, in bytes: [`Annotations::to_json`] writes nothing larger and
/// [`Annotations::from_json`] reads nothing larger. The reader parses the whole text before it
/// checks the version, so the cap bounds that work.
pub const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;

/// Why a stored form cannot be written or read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DiskError {
    /// Over [`MAX_JSON_BYTES`]. On a write, nothing is written: keep the old file.
    #[error("the stored annotations are {0} bytes, over the limit of {MAX_JSON_BYTES}")]
    TooLarge(usize),
    /// Not JSON, or not the document shape, or a field repeats. The parser's text may hold the
    /// user's text, so it is a [`Detail`] and hidden.
    #[error("the stored annotations are not a valid document: {0:?}")]
    Malformed(Detail),
    /// The document has another version. A newer one may mean something this build would drop.
    #[error(
        "the stored annotations have version {0}, this build reads version {ANNOTATIONS_VERSION}"
    )]
    UnknownVersion(u64),
    /// The document is another phone's.
    #[error("the stored annotations belong to another phone")]
    OtherPhone,
    /// The shape is right, a value or an id rule is not. The text is fixed.
    #[error("the stored annotations break a rule: {0}")]
    Invalid(&'static str),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Doc {
    version: u32,
    device: String,
    next_layer: u32,
    next_mark: u32,
    layers: Vec<DocLayer>,
}

/// The first field only. Serde's derive refuses a field that repeats, so `version` is read once.
#[derive(Deserialize)]
struct Probe {
    version: u64,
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

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DocSurface {
    /// A struct variant: serde refuses an unknown field only in one.
    Dock {},
    Page {
        sig: Option<String>,
    },
    Folder {
        sig: Option<String>,
        page: u16,
    },
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DocItem {
    Display {
        id: String,
    },
    Folder {
        sig: Option<String>,
    },
    Anon {
        base: String,
        alone: bool,
        #[serde(rename = "in")]
        within: Option<DocSurface>,
    },
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DocMark {
    Item {
        id: u32,
        item: DocItem,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        tone: Tone,
    },
    Surface {
        id: u32,
        on: DocSurface,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        tone: Tone,
    },
    Region {
        id: u32,
        on: DocSurface,
        rect: [f32; 4],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        tone: Tone,
    },
    Stroke {
        id: u32,
        on: DocSurface,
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
        on: DocSurface,
        at: [f32; 2],
        text: String,
    },
}

impl DocMark {
    pub(super) fn kind_name(&self) -> &'static str {
        match self {
            DocMark::Item { .. } => "item",
            DocMark::Surface { .. } => "surface",
            DocMark::Region { .. } => "region",
            DocMark::Stroke { .. } => "stroke",
            DocMark::Arrow { .. } => "arrow",
            DocMark::Text { .. } => "text",
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "anchor", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DocAnchor {
    Item { item: DocItem },
    Cell { on: DocSurface, cell: u8 },
    Point { on: DocSurface, at: [f32; 2] },
}

/// The digest a document stores for its phone. `same_device` is case-insensitive, so is this.
fn device_digest(device: &Udid) -> String {
    let mut h = Sha256::new();
    h.update(b"tidy-annot-device-1\0");
    h.update(device.as_str().to_ascii_lowercase().as_bytes());
    hex(&h.finalize().into())
}

// ---- writing: session keys to signatures -------------------------------------------------------

fn doc_surface(ix: &Index, s: Surface) -> DocSurface {
    match s {
        Surface::Dock => DocSurface::Dock {},
        Surface::Page(k) => DocSurface::Page {
            sig: ix.page_sig(k).map(|s| hex(&s)),
        },
        Surface::Folder { folder, page } => DocSurface::Folder {
            sig: ix.folder_sig(folder).map(|s| hex(&s)),
            page,
        },
    }
}

fn doc_item(ix: &Index, id: &ItemId) -> DocItem {
    match id {
        ItemId::Display(d) => DocItem::Display {
            id: d.as_str().to_owned(),
        },
        ItemId::Folder(k) => DocItem::Folder {
            sig: ix.folder_sig(*k).map(|s| hex(&s)),
        },
        ItemId::Anon(a) => {
            let within = ix.surface_of(id);
            DocItem::Anon {
                base: a.base().iter().fold(String::new(), |mut s, b| {
                    use std::fmt::Write as _;
                    let _ = write!(s, "{b:02x}");
                    s
                }),
                alone: within.is_some() && ix.alone(a),
                within: within.map(|s| doc_surface(ix, s)),
            }
        }
    }
}

fn doc_note(n: Option<&Note>) -> Option<String> {
    n.map(|n| n.as_str().to_owned())
}

fn doc_pt(p: GridPt) -> [f32; 2] {
    [p.x(), p.y()]
}

fn doc_anchor(ix: &Index, a: &Anchor) -> DocAnchor {
    match a {
        Anchor::Item(id) => DocAnchor::Item {
            item: doc_item(ix, id),
        },
        Anchor::Cell { on, cell } => DocAnchor::Cell {
            on: doc_surface(ix, *on),
            cell: cell.get(),
        },
        Anchor::Point { on, at } => DocAnchor::Point {
            on: doc_surface(ix, *on),
            at: doc_pt(*at),
        },
    }
}

/// The stored form of a bound mark, its references as signatures in `ix`'s layout.
pub(super) fn doc_mark(ix: &Index, id: MarkId, kind: &AnnotationKind) -> DocMark {
    let id = id.get();
    match kind {
        AnnotationKind::Item { item, note, tone } => DocMark::Item {
            id,
            item: doc_item(ix, item),
            note: doc_note(note.as_ref()),
            tone: *tone,
        },
        AnnotationKind::Whole { on, note, tone } => DocMark::Surface {
            id,
            on: doc_surface(ix, *on),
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
            on: doc_surface(ix, *on),
            rect: [rect.x(), rect.y(), rect.w(), rect.h()],
            note: doc_note(note.as_ref()),
            tone: *tone,
        },
        AnnotationKind::Stroke(s) => DocMark::Stroke {
            id,
            on: doc_surface(ix, s.on()),
            points: s.points().iter().map(|p| doc_pt(*p)).collect(),
            width: s.width(),
            closed: s.closed(),
            note: doc_note(s.note()),
        },
        AnnotationKind::Arrow { from, to, note } => DocMark::Arrow {
            id,
            from: doc_anchor(ix, from),
            to: doc_anchor(ix, to),
            note: doc_note(note.as_ref()),
        },
        AnnotationKind::Text { on, at, text } => DocMark::Text {
            id,
            on: doc_surface(ix, *on),
            at: doc_pt(*at),
            text: text.as_str().to_owned(),
        },
    }
}

// ---- reading: checks, and signatures to session keys -------------------------------------------

/// Binds the references of one stored mark to a layout. Every value is checked whether it binds
/// or not; the first reference that does not bind is recorded and a placeholder stands in, so
/// the mark is checked in full and then kept unbound.
struct Binder<'a> {
    ix: &'a Index,
    gone: Option<Gone>,
}

const BAD_SIG: DiskError = DiskError::Invalid("a signature is not 64 hex digits");

fn sig(s: Option<&String>) -> Result<Option<[u8; 32]>, DiskError> {
    s.map(|s| hex32(s).ok_or(BAD_SIG)).transpose()
}

impl Binder<'_> {
    fn miss<T>(&mut self, gone: Gone, placeholder: T) -> T {
        self.gone.get_or_insert(gone);
        placeholder
    }

    fn bound<T>(&mut self, r: Result<T, Gone>, placeholder: T) -> T {
        match r {
            Ok(v) => v,
            Err(g) => self.miss(g, placeholder),
        }
    }

    /// The surface, or why it does not bind; `Err` for a value that breaks a rule.
    fn try_surface(&self, s: &DocSurface) -> Result<Result<Surface, Gone>, DiskError> {
        Ok(match s {
            DocSurface::Dock {} => Ok(Surface::Dock),
            DocSurface::Page { sig: s } => match sig(s.as_ref())? {
                Some(s) => self.ix.page(&s).map(Surface::Page),
                None => Err(Gone::Page),
            },
            DocSurface::Folder { sig: s, page } => {
                if usize::from(*page) >= crate::layout::MAX_PLACES {
                    return Err(DiskError::Invalid("a folder page is out of range"));
                }
                match sig(s.as_ref())? {
                    Some(s) => self.ix.folder(&s, *page).map(|folder| Surface::Folder {
                        folder,
                        page: *page,
                    }),
                    None => Err(Gone::Folder),
                }
            }
        })
    }

    fn surface(&mut self, s: &DocSurface) -> Result<Surface, DiskError> {
        let r = self.try_surface(s)?;
        Ok(self.bound(r, Surface::Dock))
    }

    fn item(&mut self, i: &DocItem) -> Result<ItemId, DiskError> {
        let placeholder = ItemId::Anon(AnonId::from_base([0; 12], 0));
        Ok(match i {
            DocItem::Display { id } => ItemId::Display(
                DisplayId::parse(id).map_err(|_| DiskError::Invalid("a display id is empty"))?,
            ),
            DocItem::Folder { sig: s } => {
                let r = match sig(s.as_ref())? {
                    // A folder that does not bind is a gone item, as in a resolution.
                    Some(s) => self
                        .ix
                        .folder(&s, 0)
                        .map(ItemId::Folder)
                        .map_err(|g| if g == Gone::Ambiguous { g } else { Gone::Item }),
                    None => Err(Gone::Item),
                };
                self.bound(r, placeholder)
            }
            DocItem::Anon {
                base,
                alone,
                within,
            } => {
                let base = hex_bytes::<12>(base)
                    .ok_or(DiskError::Invalid("an anon base is not 24 hex digits"))?;
                let within = within.as_ref().map(|s| self.try_surface(s)).transpose()?;
                let r = self.ix.anon(base, *alone, within);
                self.bound(r, placeholder)
            }
        })
    }

    fn anchor(&mut self, a: &DocAnchor) -> Result<Anchor, DiskError> {
        Ok(match a {
            DocAnchor::Item { item } => Anchor::Item(self.item(item)?),
            DocAnchor::Cell { on, cell } => Anchor::Cell {
                on: self.surface(on)?,
                cell: Cell::new(*cell).ok_or(DiskError::Invalid("a cell is over 31"))?,
            },
            DocAnchor::Point { on, at } => Anchor::Point {
                on: self.surface(on)?,
                at: pt(*at)?,
            },
        })
    }
}

fn pt(p: [f32; 2]) -> Result<GridPt, DiskError> {
    GridPt::new(p[0], p[1]).map_err(|_| DiskError::Invalid("a coordinate is out of range"))
}

fn note(n: Option<&String>) -> Result<Option<Note>, DiskError> {
    n.map(|t| Note::new(t).map_err(|_| DiskError::Invalid("a note is too long")))
        .transpose()
}

/// Check one stored mark and bind it to `ix`'s layout: `Err` when a value breaks a rule, `Ok(Err)`
/// with what is gone when a reference does not bind.
pub(super) fn bind_mark(
    m: &DocMark,
    ix: &Index,
) -> Result<Result<AnnotationKind, Gone>, DiskError> {
    let mut b = Binder { ix, gone: None };
    let kind = match m {
        DocMark::Item {
            item,
            note: n,
            tone,
            ..
        } => AnnotationKind::Item {
            item: b.item(item)?,
            note: note(n.as_ref())?,
            tone: *tone,
        },
        DocMark::Surface {
            on, note: n, tone, ..
        } => AnnotationKind::Whole {
            on: b.surface(on)?,
            note: note(n.as_ref())?,
            tone: *tone,
        },
        DocMark::Region {
            on,
            rect: r,
            note: n,
            tone,
            ..
        } => AnnotationKind::Region {
            on: b.surface(on)?,
            rect: GridRect::new(r[0], r[1], r[2], r[3])
                .map_err(|_| DiskError::Invalid("a rectangle is out of range"))?,
            note: note(n.as_ref())?,
            tone: *tone,
        },
        DocMark::Stroke {
            on,
            points,
            width,
            closed,
            note: n,
            ..
        } => {
            let on = b.surface(on)?;
            let points = points
                .iter()
                .map(|p| pt(*p))
                .collect::<Result<Vec<_>, _>>()?;
            AnnotationKind::Stroke(
                Stroke::stored(on, points, *width, *closed, note(n.as_ref())?).map_err(|_| {
                    DiskError::Invalid("a stroke has no points, too many, or a bad width")
                })?,
            )
        }
        DocMark::Arrow {
            from, to, note: n, ..
        } => AnnotationKind::Arrow {
            from: b.anchor(from)?,
            to: b.anchor(to)?,
            note: note(n.as_ref())?,
        },
        DocMark::Text { on, at, text, .. } => AnnotationKind::Text {
            on: b.surface(on)?,
            at: pt(*at)?,
            text: Note::new(text).map_err(|_| DiskError::Invalid("a text is too long"))?,
        },
    };
    Ok(match b.gone {
        None => Ok(kind),
        Some(g) => Err(g),
    })
}

fn mark_id(m: &DocMark) -> u32 {
    match m {
        DocMark::Item { id, .. }
        | DocMark::Surface { id, .. }
        | DocMark::Region { id, .. }
        | DocMark::Stroke { id, .. }
        | DocMark::Arrow { id, .. }
        | DocMark::Text { id, .. } => *id,
    }
}

fn to_doc(a: &Annotations, device: &Udid, layout: &Layout) -> Doc {
    let ix = Index::new(layout);
    let (next_layer, next_mark) = a.counters();
    Doc {
        version: ANNOTATIONS_VERSION,
        device: device_digest(device),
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
                marks: l
                    .marks()
                    .iter()
                    .map(|m| match &m.body {
                        Body::Bound(kind) => doc_mark(&ix, m.id(), kind),
                        Body::Unbound(u) => u.doc().clone(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// The checks, in order:
///
/// - the document is `device`'s;
/// - at most [`MAX_LAYERS`] layers; the first is the user's with id 1 and the second the
///   assistant's own with id 2 and no proposal;
/// - layer ids are unique and below `next_layer`; mark ids are unique over all layers, from 1, and
///   below `next_mark`; a proposal has one layer;
/// - at most [`MAX_MARKS_PER_LAYER`] marks in a layer;
/// - every mark is valid as a new one would be (see [`Note::new`], [`Stroke::stored`],
///   [`GridPt::new`], [`GridRect::new`]), and every signature is 64 hex digits.
///
/// A mark that passes but does not bind to `layout` is kept unbound.
fn from_doc(d: Doc, device: &Udid, layout: &Layout) -> Result<Annotations, DiskError> {
    if d.version != ANNOTATIONS_VERSION {
        return Err(DiskError::UnknownVersion(u64::from(d.version)));
    }
    if d.device != device_digest(device) {
        return Err(DiskError::OtherPhone);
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
    let ix = Index::new(layout);
    let mut layer_ids = BTreeSet::new();
    let mut mark_ids = BTreeSet::new();
    let mut proposals = BTreeSet::new();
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
            let id = mark_id(&m);
            if id == 0 || id >= d.next_mark || !mark_ids.insert(id) {
                return Err(DiskError::Invalid(
                    "a mark id repeats, is 0, or is not below the counter",
                ));
            }
            let body = match bind_mark(&m, &ix)? {
                Ok(kind) => Body::Bound(kind),
                Err(gone) => Body::Unbound(Box::new(Unbound::new(m, gone))),
            };
            marks.push(Annotation {
                id: MarkId::stored(id),
                body,
            });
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

pub(super) fn to_json(
    a: &Annotations,
    device: &Udid,
    layout: &Layout,
) -> Result<String, DiskError> {
    let json = serde_json::to_string(&to_doc(a, device, layout)).expect("plain data serializes");
    if json.len() > MAX_JSON_BYTES {
        return Err(DiskError::TooLarge(json.len()));
    }
    Ok(json)
}

fn malformed(e: &serde_json::Error) -> DiskError {
    DiskError::Malformed(Detail::new(e.to_string()))
}

pub(super) fn from_json(
    json: &str,
    device: &Udid,
    layout: &Layout,
) -> Result<Annotations, DiskError> {
    if json.len() > MAX_JSON_BYTES {
        return Err(DiskError::TooLarge(json.len()));
    }
    // Straight from the text, never through `serde_json::Value`: a map keeps only the last of a
    // repeated key, and the derive refuses a repeated field.
    let probe: Probe = serde_json::from_str(json).map_err(|e| malformed(&e))?;
    if probe.version != u64::from(ANNOTATIONS_VERSION) {
        return Err(DiskError::UnknownVersion(probe.version));
    }
    let doc: Doc = serde_json::from_str(json).map_err(|e| malformed(&e))?;
    from_doc(doc, device, layout)
}
