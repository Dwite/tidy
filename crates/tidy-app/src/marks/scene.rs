//! What the marks look like on the screen, as plain data: one [`Figure`] per mark that has a
//! place on the surfaces the screen shows. The element builder in [`crate::view`] draws it, and
//! the tests read it without a window.
//!
//! A figure is the mark *resolved*: an item mark sits on the item's art where the item is now, a
//! stroke on its surface's grid. A mark whose target is gone has no figure (it is an orphan, and
//! the side list shows it). A mark on a page the screen does not show has none either.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use tidy_core::annot::{Anchor, AnnotationKind, Annotations, Author, Geometry, Note, Resolution};
use tidy_core::{Layout, MarkId, Surface, Tone};

use super::frame::{Frame, frame_of};
use super::{Canvas, Gesture, Marks};
use crate::geo::Rect;

/// Who made a mark: how it is drawn, and how it is named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voice {
    /// The person: a solid line in the colour of the tone.
    You,
    /// The assistant: a dashed line in its own colour, with an "AI" badge.
    Assistant,
}

/// The shape of a figure, in screen points of the phone's screen.
#[derive(Clone, Debug, PartialEq)]
pub enum Form {
    /// The box around an item's art.
    Ring(Rect),
    /// A region, or a whole surface.
    Area(Rect),
    /// A freehand line, or a loop when `closed`. `width` is in screen points.
    Line {
        points: Vec<[f32; 2]>,
        closed: bool,
        width: f32,
    },
    /// An arrow between two points.
    Arrow { from: [f32; 2], to: [f32; 2] },
    /// A text on the canvas. Private text: `Debug` shows its length.
    Text { at: [f32; 2], text: Note },
}

/// One mark, ready to draw.
#[derive(Clone, Debug, PartialEq)]
pub struct Figure {
    /// The mark. `None` for the gesture in flight.
    pub id: Option<MarkId>,
    pub voice: Voice,
    pub tone: Option<Tone>,
    pub form: Form,
    /// The words for a screen reader. It names the kind and the tone, never an app.
    pub label: String,
}

fn tone_word(t: Tone) -> &'static str {
    match t {
        Tone::Note => "note",
        Tone::Keep => "keep",
        Tone::Move => "move",
        Tone::Remove => "remove",
    }
}

fn label(voice: Voice, kind: &str, tone: Option<Tone>, covers: Option<usize>) -> String {
    let who = match voice {
        Voice::You => "Your mark",
        Voice::Assistant => "Assistant mark",
    };
    let mut out = format!("{who}: {kind}");
    if let Some(t) = tone {
        out.push_str(", ");
        out.push_str(tone_word(t));
    }
    if let Some(n) = covers {
        let _ = write!(out, ", {n} app{}", if n == 1 { "" } else { "s" });
    }
    out
}

/// The surfaces the screen shows, each with its geometry.
struct Shown {
    frames: Vec<(Frame, Option<Geometry>)>,
}

impl Shown {
    fn of(scene: &Canvas<'_>) -> Self {
        let layout = scene.layout;
        let grid = layout.grid();
        let mut surfaces = Vec::new();
        if let Some((key, _)) = scene.open {
            surfaces.push(Surface::folder(key));
        } else {
            surfaces.push(Surface::Dock);
            if let Some(p) = layout.pages().get(scene.page) {
                surfaces.push(Surface::Page(p.key()));
            }
        }
        let _ = grid;
        let frames = surfaces
            .into_iter()
            .filter_map(|s| frame_of(layout, scene.page, scene.open, s))
            .map(|f| {
                let g = Geometry::of_surface(layout, f.surface()).ok();
                (f, g)
            })
            .collect();
        Self { frames }
    }

    fn frame(&self, surface: Surface) -> Option<&(Frame, Option<Geometry>)> {
        self.frames.iter().find(|(f, _)| f.surface() == surface)
    }

    /// The middle of an arrow's end on the screen, if it is on a shown surface.
    fn end(&self, a: &Anchor, item_at: &BTreeMap<tidy_core::ItemId, Surface>) -> Option<[f32; 2]> {
        match a {
            Anchor::Item(id) => {
                let surface = *item_at.get(id)?;
                let (frame, geom) = self.frame(surface)?;
                let slot = geom.as_ref()?.slot_of(id)?;
                Some(frame.item_rect(slot).center())
            }
            Anchor::Cell { on, cell } => {
                let (frame, _) = self.frame(*on)?;
                let (cols, c) = (frame.cols().max(1), cell.get());
                let p = tidy_core::annot::GridPt::new(
                    f32::from(c % cols) + 0.5,
                    f32::from(c / cols) + 0.5,
                )
                .ok()?;
                Some(frame.to_screen(p))
            }
            Anchor::Point { on, at } => Some(self.frame(*on)?.0.to_screen(*at)),
        }
    }
}

/// The figures of every mark with a place on the screen, the person's and the assistant's, layer
/// by layer, oldest first. The assistant's are left out when `show_assistant` is off.
#[must_use]
pub fn figures(notes: &Annotations, scene: &Canvas<'_>, show_assistant: bool) -> Vec<Figure> {
    let shown = Shown::of(scene);
    let res: Resolution = notes.resolve(scene.layout);
    let item_at: BTreeMap<_, _> = items_surfaces(scene.layout);
    let mut out = Vec::new();
    for layer in notes.layers().iter().filter(|l| l.visible()) {
        let voice = match layer.author() {
            Author::User => Voice::You,
            Author::Assistant { .. } => Voice::Assistant,
        };
        if voice == Voice::Assistant && !show_assistant {
            continue;
        }
        for mark in layer.marks() {
            let (Some(kind), Some(live)) = (mark.kind(), res.get(mark.id())) else {
                continue;
            };
            if let Some(f) = figure(
                &shown,
                &item_at,
                voice,
                mark.id(),
                kind,
                live.at(),
                live.covers(),
            ) {
                out.push(f);
            }
        }
    }
    out
}

fn items_surfaces(layout: &Layout) -> BTreeMap<tidy_core::ItemId, Surface> {
    let mut out = BTreeMap::new();
    let dock = Surface::Dock;
    for t in layout.dock() {
        out.insert(t.id(), dock);
    }
    for page in layout.pages() {
        for t in page.tiles() {
            out.insert(t.id(), Surface::Page(page.key()));
        }
    }
    for (surface, id) in folder_items(layout) {
        out.insert(id, surface);
    }
    out
}

fn folder_items(layout: &Layout) -> Vec<(Surface, tidy_core::ItemId)> {
    use tidy_core::{DockTile, Tile};
    let dock = layout.dock().iter().filter_map(|t| match t {
        DockTile::Folder(f) => Some(f),
        DockTile::Icon(_) => None,
    });
    let pages = layout
        .pages()
        .iter()
        .flat_map(|p| p.tiles())
        .filter_map(|t| match t {
            Tile::Folder(f) => Some(f),
            _ => None,
        });
    dock.chain(pages)
        .flat_map(|f| {
            f.pages().iter().enumerate().flat_map(move |(i, page)| {
                let surface = Surface::Folder {
                    folder: f.key(),
                    page: u16::try_from(i).unwrap_or(u16::MAX),
                };
                page.icons().map(move |icon| (surface, icon.id().clone()))
            })
        })
        .collect()
}

#[allow(clippy::too_many_lines)]
fn figure(
    shown: &Shown,
    item_at: &BTreeMap<tidy_core::ItemId, Surface>,
    voice: Voice,
    id: MarkId,
    kind: &AnnotationKind,
    at: Surface,
    covers: Option<&[tidy_core::ItemId]>,
) -> Option<Figure> {
    let (frame, geom) = shown.frame(at)?;
    let count = covers.map(<[_]>::len);
    let make = |form: Form, tone: Option<Tone>, count: Option<usize>| Figure {
        id: Some(id),
        voice,
        tone,
        form,
        label: label(voice, kind.name(), tone, count),
    };
    match kind {
        AnnotationKind::Item { item, tone, .. } => {
            let slot = geom.as_ref()?.slot_of(item)?;
            Some(make(Form::Ring(frame.item_rect(slot)), Some(*tone), None))
        }
        AnnotationKind::Whole { tone, .. } => {
            Some(make(Form::Area(frame.area()), Some(*tone), None))
        }
        AnnotationKind::Region { rect, tone, .. } => Some(make(
            Form::Area(frame.rect_to_screen(*rect)),
            Some(*tone),
            count,
        )),
        AnnotationKind::Stroke(s) => {
            let points = s.points().iter().map(|p| frame.to_screen(*p)).collect();
            let width = (s.width() * frame.cell()[0]).clamp(3.0, 12.0);
            Some(make(
                Form::Line {
                    points,
                    closed: s.closed(),
                    width,
                },
                None,
                count,
            ))
        }
        AnnotationKind::Arrow { from, to, .. } => Some(make(
            Form::Arrow {
                from: shown.end(from, item_at)?,
                to: shown.end(to, item_at)?,
            },
            None,
            None,
        )),
        AnnotationKind::Text { at: p, text, .. } => Some(make(
            Form::Text {
                at: frame.to_screen(*p),
                text: text.clone(),
            },
            None,
            None,
        )),
    }
}

/// The gesture in flight, as a figure.
pub(super) fn draft(g: &Gesture) -> Option<Figure> {
    let you = |form, label: &str| Figure {
        id: None,
        voice: Voice::You,
        tone: None,
        form,
        label: label.to_owned(),
    };
    match g {
        Gesture::Pen { points, .. } if points.len() >= 2 => Some(you(
            Form::Line {
                points: points.clone(),
                closed: false,
                width: 4.0,
            },
            "Drawing",
        )),
        Gesture::Marquee { frame, from, to } => {
            let (a, b) = (frame.to_grid(*from), frame.to_grid(*to));
            let r = frame.rect_to_screen(tidy_core::annot::GridRect::from_corners(a, b));
            Some(you(Form::Area(r), "Selecting a region"))
        }
        _ => None,
    }
}

impl Marks {
    /// Every mark with a place on the screen, as figures. See [`figures`].
    #[must_use]
    pub fn figures(&self, scene: &Canvas<'_>) -> Vec<Figure> {
        figures(&self.notes, scene, self.show_assistant)
    }
}

/// One line of the list of marks: every mark of every layer, live or orphaned.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: MarkId,
    pub voice: Voice,
    pub tone: Option<Tone>,
    /// A few words: "Keep icon", "Loop", "Move region".
    pub title: String,
    /// The words for a screen reader.
    pub label: String,
    /// How many icons the mark covers, when it covers any and the cover is known.
    pub covers: Option<usize>,
    /// The mark's target is gone from the layout.
    pub orphan: bool,
}

fn title(kind: &AnnotationKind) -> String {
    let word = |t: Tone| {
        let w = tone_word(t);
        format!("{}{}", w[..1].to_uppercase(), &w[1..])
    };
    match kind {
        AnnotationKind::Item { tone, .. } => format!("{} icon", word(*tone)),
        AnnotationKind::Whole { tone, .. } => format!("{} page", word(*tone)),
        AnnotationKind::Region { tone, .. } => format!("{} region", word(*tone)),
        AnnotationKind::Stroke(s) if s.closed() => "Loop".to_owned(),
        AnnotationKind::Stroke(_) => "Line".to_owned(),
        AnnotationKind::Arrow { .. } => "Arrow".to_owned(),
        AnnotationKind::Text { .. } => "Text".to_owned(),
    }
}

fn tone_of(kind: &AnnotationKind) -> Option<Tone> {
    match kind {
        AnnotationKind::Item { tone, .. }
        | AnnotationKind::Whole { tone, .. }
        | AnnotationKind::Region { tone, .. } => Some(*tone),
        _ => None,
    }
}

/// Every mark as a row, layer by layer, oldest first.
#[must_use]
pub fn rows(notes: &Annotations, layout: &Layout) -> Vec<Row> {
    let res = notes.resolve(layout);
    let mut out = Vec::new();
    for layer in notes.layers() {
        let voice = match layer.author() {
            Author::User => Voice::You,
            Author::Assistant { .. } => Voice::Assistant,
        };
        for mark in layer.marks() {
            let live = res.get(mark.id());
            let (title, tone) = mark.kind().map_or_else(
                || (mark.kind_name().to_owned(), None),
                |k| (title(k), tone_of(k)),
            );
            let covers = live.and_then(|l| l.covers()).map(<[_]>::len).filter(|_| {
                matches!(
                    mark.kind(),
                    Some(AnnotationKind::Region { .. } | AnnotationKind::Stroke(_))
                )
            });
            out.push(Row {
                id: mark.id(),
                voice,
                tone,
                label: label(voice, mark.kind_name(), tone, covers),
                title,
                covers,
                orphan: live.is_none(),
            });
        }
    }
    out
}
