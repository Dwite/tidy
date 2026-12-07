//! The marks on the canvas: the overlay over the phone's screen, the tool palette in the toolbar,
//! the options above the phone, and the list of marks in the inspector.
//!
//! The person's marks are solid lines in the colour of their tone. The assistant's are dashed, in
//! one violet of their own, with an "AI" badge, so a glance tells whose mark it is. The overlay
//! has no handler in the Arrange tool, so it never takes a press from a tile; the Mark and Pen
//! tools put a canvas over it that takes the drag.

use rune::{
    Color, Cursor, El, LineCap, ScrollSpec, Shape, TextStyle, canvas, col, el, oklch, row, text,
};
use tidy_core::{MarkId, Tone};

use super::controls::{pill, rule};
use super::glyphs::{self, glyph};
use super::theme::{Theme, ty};
use crate::geo::{self, Rect};
use crate::marks::Tool;
use crate::marks::scene::{Figure, Form, Voice, rows};
use crate::state::Tidy;

/// A slip of the glyphs: a cross, a pointer, a squiggle and a spark, on the 24-point grid.
const CROSS: &[&str] = &["M18 6 6 18", "m6 6 12 12"];
const POINTER: &[&str] = &["M4 4l7.07 17 2.51-7.39L21 11.07z"];
const SQUIGGLE: &[&str] = &["M3 17c3-6 5 4 8-2s5-8 10-5"];
const SPARK: &[&str] = &["M12 3l1.9 5.6L19.5 10l-5.6 1.9L12 17.5l-1.9-5.6L4.5 10l5.6-1.9z"];
const TRASH: &[&str] = &[
    "M3 6h18",
    "M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6",
    "M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2",
];

/// The colour of a tone.
#[must_use]
pub fn tone_color(t: &Theme, tone: Tone) -> Color {
    match tone {
        Tone::Note => t.accent,
        Tone::Keep => t.success,
        Tone::Move => t.warning,
        Tone::Remove => t.danger,
    }
}

/// The assistant's colour: a violet no tone uses.
#[must_use]
pub fn assistant_color(t: &Theme) -> Color {
    if t.dark {
        oklch(0.74, 0.15, 300.0)
    } else {
        oklch(0.56, 0.21, 300.0)
    }
}

fn tone_word(tone: Tone) -> &'static str {
    match tone {
        Tone::Note => "Note",
        Tone::Keep => "Keep",
        Tone::Move => "Move",
        Tone::Remove => "Remove",
    }
}

fn ink(t: &Theme, f: &Figure) -> Color {
    match (f.voice, f.tone) {
        (Voice::Assistant, _) => assistant_color(t),
        (Voice::You, Some(tone)) => tone_color(t, tone),
        (Voice::You, None) => t.accent,
    }
}

fn tone_glyph(tone: Tone) -> &'static [&'static str] {
    match tone {
        Tone::Note => glyphs::PENCIL,
        Tone::Keep => glyphs::CHECK,
        Tone::Move => glyphs::MOVE,
        Tone::Remove => CROSS,
    }
}

/// A badge on a ring: the tone's glyph for the person, on the top-right corner, and a spark and
/// "AI" for the assistant, on the top-left. The corners differ so that both stay readable when the
/// person and the assistant mark one icon.
fn badge(t: &Theme, f: &Figure, color: Color, w: f32) -> El {
    match (f.voice, f.tone) {
        (Voice::Assistant, _) => row()
            .key("badge-ai")
            .absolute(-7.0, -10.0)
            .h(16.0)
            .px(5.0)
            .gap(2.0)
            .radius(8.0)
            .fill(color)
            .items_center()
            .child(glyph(SPARK, 9.0, 2.0, Color::WHITE))
            .child(
                text("AI")
                    .font(TextStyle::new(9.0, 700.0))
                    .color(Color::WHITE),
            ),
        (Voice::You, tone) => row()
            .key("badge-you")
            .absolute(w - 11.0, -9.0)
            .size(18.0, 18.0)
            .radius(9.0)
            .fill(color)
            .border(1.5, t.card)
            .center()
            .child(glyph(
                tone_glyph(tone.unwrap_or(Tone::Note)),
                10.0,
                2.4,
                Color::WHITE,
            )),
    }
}

/// A box with a tinted fill and an outline: a ring around an icon, or a region.
#[allow(clippy::many_single_char_names)] // a rectangle's x, y, w, h
fn boxed(t: &Theme, f: &Figure, key: &str, r: Rect, pad: f32, radius: f32) -> El {
    let color = ink(t, f);
    let w = r.w + 2.0 * pad;
    let mut b = el()
        .key(key.to_owned())
        .label(f.label.clone())
        .absolute(r.x - pad, r.y - pad)
        .size(w, r.h + 2.0 * pad)
        .radius(radius)
        .continuous_corners()
        .fill(color.alpha(0.14))
        .border(2.5, color);
    if f.voice == Voice::Assistant {
        b = b.border_dash(5.0, 3.5).fill(color.alpha(0.1));
    }
    if matches!(f.form, Form::Ring(_)) {
        b = b.child(badge(t, f, color, w));
    }
    b
}

/// A polyline cut into dashes, `on` points drawn and `off` points skipped.
fn dashes(points: &[[f32; 2]], closed: bool, on: f32, off: f32) -> Vec<Vec<[f32; 2]>> {
    let mut path = points.to_vec();
    if closed && let Some(first) = points.first() {
        path.push(*first);
    }
    let mut out = Vec::new();
    let (mut run, mut drawing, mut left) = (Vec::new(), true, on);
    for pair in path.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let len = (b[0] - a[0]).hypot(b[1] - a[1]);
        if len <= f32::EPSILON {
            continue;
        }
        let mut at = 0.0;
        if drawing && run.is_empty() {
            run.push(a);
        }
        while len - at > left {
            at += left;
            let p = [
                a[0] + (b[0] - a[0]) * at / len,
                a[1] + (b[1] - a[1]) * at / len,
            ];
            if drawing {
                run.push(p);
                out.push(std::mem::take(&mut run));
            } else {
                run.push(p);
            }
            drawing = !drawing;
            left = if drawing { on } else { off };
        }
        left -= len - at;
        if drawing {
            run.push(b);
        }
    }
    if drawing && run.len() >= 2 {
        out.push(run);
    }
    out
}

fn bounds(points: &[[f32; 2]]) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in points {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

fn line_el(t: &Theme, f: &Figure, key: &str, points: &[[f32; 2]], closed: bool, width: f32) -> El {
    let color = ink(t, f);
    let pad = width + 3.0;
    let b = bounds(points);
    let local: Vec<[f32; 2]> = points
        .iter()
        .map(|p| [p[0] - b.x + pad, p[1] - b.y + pad])
        .collect();
    let mut shape = Shape::new();
    if closed && local.len() >= 3 {
        shape = shape.fill(local.clone(), color.alpha(0.12));
    }
    if f.voice == Voice::Assistant {
        for run in dashes(&local, closed, 7.0, 5.0) {
            shape = shape.stroke_with(run, false, width, LineCap::Round, color);
        }
    } else if local.len() == 1 {
        shape = shape.line(local[0], local[0], width, LineCap::Round, color);
    } else {
        shape = shape.stroke_with(local, closed, width, LineCap::Round, color);
    }
    canvas(shape)
        .key(key.to_owned())
        .label(f.label.clone())
        .absolute(b.x - pad, b.y - pad)
        .size(b.w + 2.0 * pad, b.h + 2.0 * pad)
}

#[allow(clippy::many_single_char_names)] // the arrow's geometry reads best in a, z, dx, dy
fn arrow_el(t: &Theme, f: &Figure, key: &str, from: [f32; 2], to: [f32; 2]) -> El {
    let color = ink(t, f);
    let pad = 14.0;
    let b = bounds(&[from, to]);
    let rel = |p: [f32; 2]| [p[0] - b.x + pad, p[1] - b.y + pad];
    let (a, z) = (rel(from), rel(to));
    let (dx, dy) = (z[0] - a[0], z[1] - a[1]);
    let len = dx.hypot(dy).max(1.0);
    let (ux, uy) = (dx / len, dy / len);
    let head = 9.0;
    let base = [z[0] - ux * head, z[1] - uy * head];
    let wing = |s: f32| [base[0] - uy * s * 5.0, base[1] + ux * s * 5.0];
    let mut shape = Shape::new();
    let tail = [base[0], base[1]];
    if f.voice == Voice::Assistant {
        for run in dashes(&[a, tail], false, 7.0, 5.0) {
            shape = shape.stroke_with(run, false, 3.0, LineCap::Round, color);
        }
    } else {
        shape = shape.line(a, tail, 3.0, LineCap::Round, color);
    }
    shape = shape.fill(vec![z, wing(1.0), wing(-1.0)], color);
    canvas(shape)
        .key(key.to_owned())
        .label(f.label.clone())
        .absolute(b.x - pad, b.y - pad)
        .size(b.w + 2.0 * pad, b.h + 2.0 * pad)
}

fn text_el(t: &Theme, f: &Figure, key: &str, at: [f32; 2], words: &str) -> El {
    let color = ink(t, f);
    row()
        .key(key.to_owned())
        .label(f.label.clone())
        .absolute(at[0], at[1])
        .max_w(geo::SCREEN_W - at[0] - 8.0)
        .px(8.0)
        .py(4.0)
        .radius(8.0)
        .fill(t.card)
        .border(1.5, color)
        .child(
            text(words.to_owned())
                .font(ty::CAPTION)
                .color(t.text)
                .truncate(),
        )
}

/// One figure as an element of the screen, keyed `mark-<id>` (`mark-draft` while it is being
/// drawn).
#[must_use]
pub fn figure_el(t: &Theme, f: &Figure) -> El {
    let key =
        f.id.map_or_else(|| "mark-draft".to_owned(), |id| format!("mark-{id}"));
    match &f.form {
        Form::Ring(r) => boxed(t, f, &key, *r, 4.0, geo::ICON_RADIUS + 4.0),
        Form::Area(r) => boxed(t, f, &key, *r, 0.0, 10.0),
        Form::Line {
            points,
            closed,
            width,
        } => line_el(t, f, &key, points, *closed, *width),
        Form::Arrow { from, to } => arrow_el(t, f, &key, *from, *to),
        Form::Text { at, text } => text_el(t, f, &key, *at, text.as_str()),
    }
}

/// The marks over the phone's screen, and, in the Mark and Pen tools, the canvas that takes the
/// drag. A child of the screen: its points are the screen's.
#[must_use]
pub fn overlay(t: &Theme, tidy: &Tidy) -> El {
    let mut layer = el()
        .key("marks")
        .absolute(0.0, 0.0)
        .size(geo::SCREEN_W, geo::SCREEN_H);
    for f in tidy.mark_figures() {
        layer = layer.child(figure_el(t, &f));
    }
    if tidy.marks().tool().marks() {
        // With a folder open only its panel takes marks: a press beside it reaches the scrim,
        // which closes the folder, as it does in Arrange.
        let area = tidy.mark_canvas().open.map_or(
            Rect::new(0.0, 0.0, geo::SCREEN_W, geo::SCREEN_H),
            |(_, panel)| panel,
        );
        layer = layer.child(
            el().key("marks-capture")
                .absolute(area.x, area.y)
                .size(area.w, area.h)
                .cursor(Cursor::Pointer)
                .on_drag(
                    move |app: &mut Tidy, d: &mut rune::Drag, tx: &mut rune::Tx| {
                        // The drag is in the capture's points; the marks take the screen's.
                        let mut on_screen = *d;
                        on_screen.start_x += area.x;
                        on_screen.start_y += area.y;
                        app.mark_drag(&on_screen, tx);
                    },
                ),
        );
    }
    layer
}

// ---- the palette ---------------------------------------------------------------------------

fn tool_segment(t: &Theme, tidy: &Tidy, key: &str, word: &str, paths: &[&str], tool: Tool) -> El {
    let on = tidy.marks().tool() == tool;
    let ink = if on { t.text } else { t.text_secondary };
    let mut s = row()
        .key(key.to_owned())
        .role("radio")
        .label(word.to_owned())
        .checked(on)
        .h(24.0)
        .px(10.0)
        .gap(5.0)
        .radius(5.5)
        .continuous_corners()
        .items_center()
        .child(glyph(paths, 14.0, 1.7, ink))
        .child(text(word.to_owned()).font(ty::BODY_EMPHASIS).color(ink));
    if on {
        s = s.fill(t.control).border(0.5, t.control_border).shadow(
            0.5,
            2.0,
            t.shadow.alpha(if t.dark { 0.0 } else { 0.18 }),
        );
    } else {
        s = s.hover_fill(t.hover);
    }
    s.focusable(true)
        .on_press(move |app: &mut Tidy| app.set_tool(tool))
}

/// The tool palette, a segmented control as macOS toolbars have it: Arrange, Mark, Draw.
#[must_use]
pub fn tools(t: &Theme, tidy: &Tidy) -> El {
    row()
        .key("tools")
        .role("radiogroup")
        .label("Tool")
        .h(28.0)
        .padding(2.0)
        .gap(1.0)
        .radius(7.5)
        .continuous_corners()
        .fill(t.hover)
        .child(tool_segment(
            t,
            tidy,
            "tool-arrange",
            "Arrange",
            glyphs::MOVE,
            Tool::Arrange,
        ))
        .child(tool_segment(
            t,
            tidy,
            "tool-mark",
            "Mark",
            POINTER,
            Tool::Mark,
        ))
        .child(tool_segment(
            t,
            tidy,
            "tool-pen",
            "Draw",
            SQUIGGLE,
            Tool::Pen,
        ))
}

fn tone_chip(t: &Theme, tidy: &Tidy, tone: Tone) -> El {
    let on = tidy.marks().tone() == tone;
    let color = tone_color(t, tone);
    let mut c = row()
        .key(format!("tone-{}", tone_word(tone).to_lowercase()))
        .role("radio")
        .label(tone_word(tone).to_owned())
        .checked(on)
        .h(24.0)
        .px(9.0)
        .gap(6.0)
        .radius(12.0)
        .items_center()
        .child(el().size(9.0, 9.0).radius(4.5).fill(color))
        .child(
            text(tone_word(tone).to_owned())
                .font(ty::CAPTION)
                .color(if on { t.text } else { t.text_secondary }),
        );
    if on {
        c = c.fill(color.alpha(0.16)).border(1.0, color.alpha(0.7));
    } else {
        c = c.border(1.0, Color::TRANSPARENT).hover_fill(t.hover);
    }
    c.focusable(true)
        .on_press(move |app: &mut Tidy| app.set_tone(tone))
}

fn small_button<F: Fn(&mut Tidy) + 'static>(
    t: &Theme,
    key: &str,
    word: &str,
    paths: &[&str],
    enabled: bool,
    on_press: F,
) -> El {
    let ink = if enabled { t.text } else { t.text_tertiary };
    let b = row()
        .key(key.to_owned())
        .role("button")
        .label(word.to_owned())
        .h(24.0)
        .px(8.0)
        .gap(5.0)
        .radius(6.0)
        .continuous_corners()
        .items_center()
        .child(glyph(paths, 13.0, 1.7, ink))
        .child(text(word.to_owned()).font(ty::CAPTION).color(ink));
    if enabled {
        b.focusable(true)
            .hover_fill(t.hover)
            .press_fill(t.pressed)
            .on_press(on_press)
    } else {
        b.disabled(true)
    }
}

/// The bar over the phone while a mark tool is on: the tone to mark with, undo, clear, and the
/// switch for the assistant's marks.
#[must_use]
pub fn options(t: &Theme, tidy: &Tidy) -> Option<El> {
    let marks = tidy.marks();
    let tool = marks.tool();
    if !tool.marks() {
        return None;
    }
    let mut inner = row()
        .h(32.0)
        .px(8.0)
        .gap(4.0)
        .radius(16.0)
        .fill(t.card)
        .border(1.0, t.separator)
        .shadow(2.0, 10.0, t.shadow.alpha(0.18))
        .items_center();
    if tool == Tool::Mark {
        for tone in [Tone::Note, Tone::Keep, Tone::Move, Tone::Remove] {
            inner = inner.child(tone_chip(t, tidy, tone));
        }
    } else {
        inner = inner.child(
            text("Circle icons to select them, or draw a line to point")
                .font(ty::CAPTION)
                .color(t.text_secondary)
                .px(6.0),
        );
    }
    inner = inner
        .child(el().w(1.0).h(16.0).fill(t.separator))
        .child(small_button(
            t,
            "mark-undo",
            "Undo",
            glyphs::UNDO,
            marks.can_undo(),
            |app: &mut Tidy| {
                app.undo_mark();
            },
        ))
        .child(small_button(
            t,
            "mark-clear",
            "Clear",
            TRASH,
            marks.user_count() > 0,
            |app: &mut Tidy| app.clear_marks(),
        ));
    if marks.assistant_count() > 0 {
        let show = marks.show_assistant();
        inner = inner.child(small_button(
            t,
            "mark-ai-toggle",
            if show { "Hide AI" } else { "Show AI" },
            SPARK,
            true,
            move |app: &mut Tidy| app.set_show_assistant_marks(!show),
        ));
    }
    Some(
        row()
            .key("mark-options")
            .absolute(0.0, 8.0)
            .w_full()
            .center()
            .child(inner),
    )
}

// ---- the list ------------------------------------------------------------------------------

/// A row of the list, and the most the list takes of the inspector before it scrolls.
const ROW_H: f32 = 40.0;
const MAX_LIST: f32 = 168.0;

/// The inspector's list of marks, with the marks whose target is gone marked as such. `None`
/// when there are no marks.
#[must_use]
pub fn list(t: &Theme, tidy: &Tidy) -> Option<El> {
    let rows = rows(tidy.marks().notes(), tidy.draft());
    if rows.is_empty() {
        return None;
    }
    let mut body = col().w_full().pb(6.0);
    for r in &rows {
        let color = match (r.voice, r.tone) {
            (Voice::Assistant, _) => assistant_color(t),
            (Voice::You, Some(tone)) => tone_color(t, tone),
            (Voice::You, None) => t.accent,
        };
        let who = match r.voice {
            Voice::You => "You",
            Voice::Assistant => "Assistant",
        };
        let detail = if r.orphan {
            "No longer on the layout".to_owned()
        } else {
            match r.covers {
                Some(n) => format!("{who} · {n} app{}", if n == 1 { "" } else { "s" }),
                None => who.to_owned(),
            }
        };
        let id: MarkId = r.id;
        body = body.child(
            row()
                .key(format!("mark-row-{id}"))
                .role("listitem")
                .label(r.label.clone())
                .w_full()
                .px(14.0)
                .py(5.0)
                .gap(9.0)
                .items_center()
                .child(el().size(9.0, 9.0).radius(4.5).fill(if r.orphan {
                    color.alpha(0.35)
                } else {
                    color
                }))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(text(r.title.clone()).font(ty::CALLOUT).color(if r.orphan {
                            t.text_secondary
                        } else {
                            t.text
                        }))
                        .child(text(detail).font(ty::CAPTION).color(t.text_secondary)),
                )
                .child(
                    row()
                        .key(format!("mark-remove-{id}"))
                        .role("button")
                        .label("Remove mark")
                        .size(22.0, 22.0)
                        .radius(6.0)
                        .center()
                        .focusable(true)
                        .hover_fill(t.hover)
                        .help("Remove mark")
                        .on_press(move |app: &mut Tidy| app.remove_mark(id))
                        .child(glyph(CROSS, 11.0, 1.8, t.text_tertiary)),
                ),
        );
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "a layer holds at most 256 marks"
    )]
    let scroll_h = (rows.len() as f32 * ROW_H).min(MAX_LIST);
    Some(
        col()
            .key("marks-list")
            .w_full()
            .child(rule(t, false))
            .child(
                row()
                    .h(40.0)
                    .w_full()
                    .px(14.0)
                    .items_center()
                    .gap(8.0)
                    .child(text("Marks").font(ty::TITLE).color(t.text))
                    .child(pill(&rows.len().to_string(), t.text_secondary, t.hover)),
            )
            .child(
                col()
                    .w_full()
                    .h(scroll_h)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(body),
            ),
    )
}
