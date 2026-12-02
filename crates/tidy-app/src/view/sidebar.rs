//! The sidebar: the device picker (Demo only today) and the pages of the Home Screen.

use rune::{El, SystemMaterial, col, el, row, text};

use super::controls::{pill, rule};
use super::glyphs::{self, glyph};
use super::theme::{Theme, ty};
use crate::state::Tidy;

pub const WIDTH: f32 = 232.0;

/// How a sidebar row is selected: as macOS draws it, accent with white text in the key window,
/// grey when the window is in the background.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pick {
    No,
    Active,
    Inactive,
}

impl Pick {
    fn of(selected: bool, tidy: &Tidy) -> Self {
        match (selected, tidy.window_active()) {
            (false, _) => Pick::No,
            (true, true) => Pick::Active,
            (true, false) => Pick::Inactive,
        }
    }

    fn fill(self, t: &Theme) -> rune::Color {
        match self {
            Pick::No => rune::Color::TRANSPARENT,
            Pick::Active => t.accent,
            Pick::Inactive => t.selection_inactive,
        }
    }

    /// The colour of the row's text and glyph.
    fn ink(self, normal: rune::Color) -> rune::Color {
        match self {
            Pick::Active => rune::Color::WHITE,
            _ => normal,
        }
    }
}

fn row_el(t: &Theme, key: String, label: String, pick: Pick) -> El {
    let fill = pick.fill(t);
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
        .fill(fill)
        .hover_fill(if pick == Pick::No { t.hover } else { fill })
        .press_fill(if pick == Pick::No { t.pressed } else { fill })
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
        Pick::No,
    )
    .h(44.0)
    .child(badge)
    .child(names)
    .child(el().size(7.0, 7.0).radius(3.5).fill(t.success))
}

fn page_row(t: &Theme, tidy: &Tidy, i: usize) -> El {
    let page = &tidy.draft().pages()[i];
    let pick = Pick::of(i == tidy.page(), tidy);
    let items = page.tiles().len();
    let changed = tidy.page_changed(page.key());
    let mut r = row_el(t, format!("page-row-{i}"), format!("Page {}", i + 1), pick)
        .child(glyph(glyphs::PAGE, 15.0, 1.5, pick.ink(t.text_secondary)))
        .child(
            text(format!("Page {}", i + 1))
                .font(ty::BODY)
                .color(pick.ink(t.text))
                .grow(1.0),
        );
    if changed {
        r = r.child(
            el().key(format!("page-changed-{i}"))
                .size(7.0, 7.0)
                .radius(3.5)
                .fill(pick.ink(t.accent)),
        );
    }
    r.child(
        text(items.to_string()).font(ty::CAPTION).color(
            pick.ink(t.text_secondary)
                .alpha(if pick == Pick::Active { 0.8 } else { 1.0 }),
        ),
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
                .color(t.text_secondary)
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
