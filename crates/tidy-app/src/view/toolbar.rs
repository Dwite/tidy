//! The toolbar over the canvas: what is being edited, undo and redo, and the way to approval.

use rune::{El, col, el, row, text};

use super::controls::{Look, button, icon_button};
use super::glyphs;
use super::theme::{Theme, ty};
use crate::state::Tidy;

pub const HEIGHT: f32 = 52.0;

#[must_use]
pub fn toolbar(t: &Theme, tidy: &Tidy) -> El {
    let pages = tidy.page_count();
    let title = col()
        .gap(1.0)
        .child(text("Home Screen").font(ty::TITLE).color(t.text))
        .child(
            text(format!(
                "{} · {} page{}",
                tidy.device_name(),
                pages,
                if pages == 1 { "" } else { "s" }
            ))
            .font(ty::CAPTION)
            .color(t.text_secondary),
        );
    let count = tidy.lines().len();
    let review_label = if count == 0 {
        "Review Changes".to_owned()
    } else {
        format!("Review {count} Change{}", if count == 1 { "" } else { "s" })
    };
    let mut right = row()
        .gap(4.0)
        .items_center()
        .child(icon_button(
            t,
            "undo",
            "Undo",
            glyphs::UNDO,
            tidy.can_undo(),
            |app: &mut Tidy, _| app.undo(),
        ))
        .child(icon_button(
            t,
            "redo",
            "Redo",
            glyphs::REDO,
            tidy.can_redo(),
            |app: &mut Tidy, _| app.redo(),
        ))
        .child(el().w(10.0));
    if tidy.assistant().is_some() {
        right = right
            .child(super::chat::toolbar_button(t, tidy))
            .child(el().w(6.0));
    }
    if tidy.needs_check() {
        right = right.child(
            button(
                t,
                "toolbar-check-phone",
                "Check Phone",
                Look::Plain,
                true,
                |app: &mut Tidy, _| app.check_phone(),
            )
            .mr(6.0),
        );
    }
    if tidy.can_restore() {
        right = right.child(
            button(
                t,
                "restore-offer",
                "Restore Backup…",
                Look::Quiet,
                true,
                |app: &mut Tidy, _| app.show_restore(),
            )
            .mr(6.0),
        );
    }
    right = right.child(button(
        t,
        "review",
        &review_label,
        Look::Primary,
        count > 0 && tidy.can_review(),
        |app: &mut Tidy, _| app.review(),
    ));
    row()
        .key("toolbar")
        .w_full()
        .h(HEIGHT)
        .px(18.0)
        .items_center()
        .justify_between()
        .window_drag()
        .child(title)
        .child(super::marks::tools(t, tidy))
        .child(right)
}
