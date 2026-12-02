//! Buttons and small controls, drawn the way macOS draws them.

use rune::{Color, El, Tx, col, el, row, text};

use super::glyphs::glyph;
use super::theme::{Theme, ty};

pub const ICON_BUTTON: f32 = 30.0;
pub const BUTTON_H: f32 = 28.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// The one blue button of a view.
    Primary,
    /// A white (or dark-grey) button with a hairline.
    Plain,
    /// A borderless toolbar button: text only until the pointer is over it. For a way back to
    /// something, never the next step.
    Quiet,
}

/// A push button. `key` names it for tests and for keyboard focus.
#[must_use]
pub fn button<S: 'static>(
    t: &Theme,
    key: &str,
    label: &str,
    look: Look,
    enabled: bool,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let (fill, ink, edge, hover, press) = match look {
        // A disabled button of either look is a plain one with grey text: no accent fill.
        _ if !enabled => (
            t.control,
            t.text_tertiary,
            t.control_border,
            t.control,
            t.control,
        ),
        // Hover and press darken the fill, so the white label never drops below 4.5:1.
        Look::Primary => (
            t.accent_fill,
            Color::WHITE,
            Color::TRANSPARENT,
            t.accent_fill.mix(Color::BLACK, 0.08),
            t.accent_fill.mix(Color::BLACK, 0.18),
        ),
        Look::Plain => (t.control, t.text, t.control_border, t.hover, t.pressed),
        Look::Quiet => (
            Color::TRANSPARENT,
            t.text_secondary,
            Color::TRANSPARENT,
            t.hover,
            t.pressed,
        ),
    };
    let mut b = row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .h(BUTTON_H)
        .px(14.0)
        .radius(7.0)
        .continuous_corners()
        .fill(fill)
        .border(1.0, edge)
        .center()
        .child(text(label.to_owned()).font(ty::BODY_EMPHASIS).color(ink));
    if look == Look::Plain || !enabled {
        b = b.shadow(0.5, 1.5, t.shadow.alpha(if t.dark { 0.0 } else { 0.1 }));
    }
    if enabled {
        b.focusable(true)
            .hover_fill(hover)
            .press_fill(press)
            .on_press_tx(on_press)
    } else {
        b.disabled(true)
    }
}

/// A square toolbar button with a glyph.
#[must_use]
pub fn icon_button<S: 'static>(
    t: &Theme,
    key: &str,
    label: &str,
    paths: &[&str],
    enabled: bool,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let ink = if enabled { t.text } else { t.text_tertiary };
    let b = row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .size(ICON_BUTTON, BUTTON_H)
        .radius(7.0)
        .continuous_corners()
        .center()
        .child(glyph(paths, 15.0, 1.7, ink));
    if enabled {
        b.focusable(true)
            .hover_fill(t.hover)
            .press_fill(t.pressed)
            .help(label.to_owned())
            .on_press_tx(on_press)
    } else {
        b.disabled(true)
    }
}

/// A small pill: a count, a status.
#[must_use]
pub fn pill(text_: &str, ink: Color, fill: Color) -> El {
    row()
        .h(18.0)
        .px(7.0)
        .radius(9.0)
        .fill(fill)
        .center()
        .child(text(text_.to_owned()).font(ty::CAPTION).color(ink))
}

/// A hairline between panes.
#[must_use]
pub fn rule(t: &Theme, vertical: bool) -> El {
    if vertical {
        el().w(1.0).h_full().fill(t.separator)
    } else {
        el().h(1.0).w_full().fill(t.separator)
    }
}

/// A small caps section title, as Finder's sidebar has.
#[must_use]
pub fn section(t: &Theme, title: &str) -> El {
    col().px(10.0).pt(14.0).pb(4.0).child(
        text(title.to_owned())
            .font(ty::SECTION)
            .color(t.text_secondary),
    )
}
