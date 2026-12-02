//! The sidebar: the device picker (Demo only today) and the pages of the Home Screen.

use rune::{El, SystemMaterial, col, el, row, text};

use super::controls::{pill, rule};
use super::glyphs::{self, glyph};
use super::theme::{Theme, ty};
use crate::state::Tidy;

pub const WIDTH: f32 = 232.0;

fn row_el(t: &Theme, key: String, label: String, selected: bool) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .h(30.0)
        .mx(8.0)
        .px(8.0)
        .radius(7.0)
        .continuous_corners()
        .items_center()
        .gap(8.0)
        .fill(if selected {
            t.accent_soft
        } else {
            rune::Color::TRANSPARENT
        })
        .hover_fill(if selected { t.accent_soft } else { t.hover })
        .press_fill(t.pressed)
}

fn device_row(t: &Theme, tidy: &Tidy) -> El {
    let badge = row()
        .size(26.0, 26.0)
        .radius(7.0)
        .continuous_corners()
        .gradient(t.accent.mix(rune::Color::WHITE, 0.18), t.accent)
        .center()
        .child(glyph(glyphs::PHONE, 15.0, 1.6, rune::Color::WHITE));
    let names = col()
        .grow(1.0)
        .gap(1.0)
        .child(
            text(tidy.device_name().to_owned())
                .font(ty::BODY_EMPHASIS)
                .color(t.text),
        )
        .child(
            text("Simulator · iOS 27.2")
                .font(ty::CAPTION)
                .color(t.text_secondary),
        );
    row_el(
        t,
        "device-demo".to_owned(),
        tidy.device_name().to_owned(),
        true,
    )
    .h(44.0)
    .child(badge)
    .child(names)
    .child(el().size(7.0, 7.0).radius(3.5).fill(t.success))
}

fn page_row(t: &Theme, tidy: &Tidy, i: usize) -> El {
    let page = &tidy.draft().pages()[i];
    let selected = i == tidy.page();
    let items = page.tiles().len();
    let changed = tidy.page_changed(page.key());
    let mut r = row_el(
        t,
        format!("page-row-{i}"),
        format!("Page {}", i + 1),
        selected,
    )
    .child(glyph(
        glyphs::PAGE,
        15.0,
        1.5,
        if selected {
            t.accent_text
        } else {
            t.text_secondary
        },
    ))
    .child(
        text(format!("Page {}", i + 1))
            .font(ty::BODY)
            .color(if selected { t.accent_text } else { t.text })
            .grow(1.0),
    );
    if changed {
        r = r.child(
            el().key(format!("page-changed-{i}"))
                .size(7.0, 7.0)
                .radius(3.5)
                .fill(t.accent),
        );
    }
    r.child(
        text(items.to_string())
            .font(ty::CAPTION)
            .color(t.text_tertiary),
    )
    .on_press(move |app: &mut Tidy| app.set_page(i))
}

#[must_use]
pub fn sidebar(t: &Theme, tidy: &Tidy) -> El {
    let mut pages = col().gap(2.0);
    for i in 0..tidy.draft().pages().len() {
        pages = pages.child(page_row(t, tidy, i));
    }
    let footer = col()
        .mx(14.0)
        .mb(14.0)
        .padding(10.0)
        .radius(9.0)
        .continuous_corners()
        .fill(t.hover)
        .gap(3.0)
        .child(row().child(pill("DEMO", t.accent_text, t.accent_soft)))
        .child(
            text("Nothing here is a real phone.")
                .font(ty::CAPTION)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(
            text("Changes apply to a simulator. Real iPhones come later.")
                .font(ty::CAPTION)
                .color(t.text_tertiary)
                .wrap(),
        );
    col()
        .key("sidebar")
        .w(WIDTH)
        .h_full()
        .fill(t.sidebar)
        .system_material(SystemMaterial::Sidebar)
        .child(el().h(52.0).w_full().window_drag())
        .child(super::controls::section(t, "Devices"))
        .child(device_row(t, tidy))
        .child(super::controls::section(t, "Home Screen"))
        .child(pages)
        .child(el().grow(1.0))
        .child(footer)
}

#[must_use]
pub fn divider(t: &Theme) -> El {
    rule(t, true)
}
