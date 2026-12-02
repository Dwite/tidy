//! The inspector: the change list, live, one readable line per change.

use rune::{El, ScrollSpec, col, el, row, text};

use super::controls::{Look, button, pill, rule};
use super::glyphs::{self, glyph};
use super::theme::{Theme, ty};
use crate::changes::{ChangeKind, ChangeLine};
use crate::state::Tidy;

pub const WIDTH: f32 = 304.0;

fn kind_glyph(kind: ChangeKind) -> &'static [&'static str] {
    match kind {
        ChangeKind::Move => glyphs::MOVE,
        ChangeKind::Reorder => glyphs::REORDER,
        ChangeKind::Library => glyphs::LIBRARY,
        ChangeKind::Folder => glyphs::FOLDER,
        ChangeKind::Page => glyphs::PAGE,
        ChangeKind::Pin => glyphs::PIN,
        ChangeKind::Other => glyphs::PENCIL,
    }
}

fn kind_name(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Move => "Moved",
        ChangeKind::Reorder => "Reordered",
        ChangeKind::Library => "App Library",
        ChangeKind::Folder => "Folder",
        ChangeKind::Page => "Pages",
        ChangeKind::Pin => "Pinned",
        ChangeKind::Other => "Edited",
    }
}

/// A change as a row: the glyph of its kind, the sentence, and the kind in small type.
#[must_use]
pub fn change_row(t: &Theme, tidy: &Tidy, i: usize, line: &ChangeLine) -> El {
    let badge = row()
        .size(26.0, 26.0)
        .radius(7.0)
        .continuous_corners()
        .fill(t.accent_soft)
        .center()
        .child(glyph(kind_glyph(line.kind), 14.0, 1.6, t.accent_text));
    let _ = tidy;
    row()
        .key(format!("change-{i}"))
        .role("listitem")
        .label(line.text.clone())
        .w_full()
        .px(14.0)
        .py(9.0)
        .gap(10.0)
        .items_start()
        .child(badge)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(line.text.clone())
                        .font(ty::CALLOUT)
                        .color(t.text)
                        .wrap(),
                )
                .child(
                    text(kind_name(line.kind))
                        .font(ty::CAPTION)
                        .color(t.text_tertiary),
                ),
        )
}

fn empty(t: &Theme) -> El {
    col()
        .key("changes-empty")
        .w_full()
        .grow(1.0)
        .center()
        .gap(10.0)
        .px(32.0)
        .child(
            row()
                .size(44.0, 44.0)
                .radius(22.0)
                .fill(t.hover)
                .center()
                .child(glyph(glyphs::MOVE, 20.0, 1.5, t.text_tertiary)),
        )
        .child(text("No changes yet").font(ty::HEADLINE).color(t.text))
        .child(
            text("Drag an icon to a new place. Every move shows up here before anything reaches the phone.")
                .font(ty::CALLOUT)
                .color(t.text_secondary)
                .wrap(),
        )
}

#[must_use]
pub fn inspector(t: &Theme, tidy: &Tidy) -> El {
    let lines = tidy.lines();
    let header = row()
        .h(48.0)
        .w_full()
        .px(14.0)
        .items_center()
        .gap(8.0)
        .child(text("Changes").font(ty::TITLE).color(t.text))
        .child(if lines.is_empty() {
            el()
        } else {
            pill(&lines.len().to_string(), t.accent_text, t.accent_soft).key("changes-count")
        });
    let body = if lines.is_empty() {
        empty(t)
    } else {
        let mut list = col().w_full().pb(8.0);
        for (i, line) in lines.iter().enumerate() {
            list = list.child(change_row(t, tidy, i, line));
        }
        col().key("changes").w_full().grow(1.0).min_h(0.0).child(
            col()
                .key("changes-scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list),
        )
    };
    let footer = row()
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .justify_end()
        .child(button(
            t,
            "revert-all",
            "Revert All",
            Look::Plain,
            !lines.is_empty(),
            |app: &mut Tidy, _| app.revert_all(),
        ))
        .child(button(
            t,
            "review-inspector",
            "Review…",
            Look::Primary,
            !lines.is_empty(),
            |app: &mut Tidy, _| app.review(),
        ));
    col()
        .key("inspector")
        .w(WIDTH)
        .h_full()
        .fill(t.inspector)
        .child(header)
        .child(rule(t, false))
        .child(body)
        .child(rule(t, false))
        .child(footer)
}
