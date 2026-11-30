//! The Home Screen drawn with Rune: a phone frame, a 4 × 6 icon grid, page dots and a dock.

use rune::{Anim, Color, Cx, Drag, El, Phase, TextStyle, Tx, col, el, oklch, oklcha, row, text};

use crate::home::{AppId, Home};
use crate::layout::{
    BEZEL, CELL, DOCK, DOCK_INSET, DOCK_RADIUS, DOCK_TOP, DOTS_TOP, ICON, ICON_RADIUS, LABEL_GAP,
    PHONE, PHONE_RADIUS, SCREEN, SCREEN_RADIUS, slot_origin,
};

const LABEL: TextStyle = TextStyle::new(12.0, 500.0);
const CLOCK: TextStyle = TextStyle::new(17.0, 600.0);
const HELD_SCALE: f32 = 1.12;
const PAGES: u8 = 3;

struct Theme {
    backdrop: Color,
    bezel: Color,
    wallpaper: [Color; 2],
    label: Color,
    dock: Color,
    dock_edge: Color,
    dot: Color,
    dot_current: Color,
}

impl Theme {
    fn new(dark: bool) -> Theme {
        if dark {
            Theme {
                backdrop: oklch(0.16, 0.0, 0.0),
                bezel: oklch(0.08, 0.0, 0.0),
                wallpaper: [oklch(0.34, 0.09, 275.0), oklch(0.18, 0.06, 320.0)],
                label: oklch(0.97, 0.0, 0.0),
                dock: oklcha(1.0, 0.0, 0.0, 0.14),
                dock_edge: oklcha(1.0, 0.0, 0.0, 0.12),
                dot: oklcha(1.0, 0.0, 0.0, 0.35),
                dot_current: oklcha(1.0, 0.0, 0.0, 0.95),
            }
        } else {
            Theme {
                backdrop: oklch(0.95, 0.004, 260.0),
                bezel: oklch(0.2, 0.0, 0.0),
                wallpaper: [oklch(0.72, 0.11, 230.0), oklch(0.66, 0.13, 330.0)],
                label: oklch(1.0, 0.0, 0.0),
                dock: oklcha(1.0, 0.0, 0.0, 0.32),
                dock_edge: oklcha(1.0, 0.0, 0.0, 0.4),
                dot: oklcha(1.0, 0.0, 0.0, 0.45),
                dot_current: oklcha(1.0, 0.0, 0.0, 1.0),
            }
        }
    }
}

#[must_use]
pub fn view(home: &Home, cx: &mut Cx<Home>) -> El {
    let theme = Theme::new(cx.system_dark());
    col().w_full().h_full().center().fill(theme.backdrop).child(
        el().key("phone")
            .size(PHONE[0], PHONE[1])
            .padding(BEZEL)
            .radius(PHONE_RADIUS)
            .fill(theme.bezel)
            .shadow(24.0, 64.0, oklcha(0.0, 0.0, 0.0, 0.28))
            .child(screen(home, &theme)),
    )
}

fn screen(home: &Home, theme: &Theme) -> El {
    let held = home.lift();
    let mut screen = el()
        .key("screen")
        .size(SCREEN[0], SCREEN[1])
        .radius(SCREEN_RADIUS)
        .clip_rounded(SCREEN_RADIUS)
        .gradient(theme.wallpaper[0], theme.wallpaper[1])
        .child(
            text("9:41")
                .font(CLOCK)
                .color(theme.label)
                .absolute(52.0, 18.0),
        )
        .child(page_dots(theme))
        .child(dock(home, theme));
    for (slot, app) in (0u8..).zip(home.arranged()) {
        if held.is_none_or(|lift| lift.app != app) {
            screen = screen.child(cell(app, slot, None, theme));
        }
    }
    if let Some(lift) = held {
        screen = screen.child(cell(lift.app, lift.from, Some(lift.offset), theme));
    }
    screen
}

/// One app: icon and label, sitting in `slot`. A held icon stays laid out in the slot it was
/// lifted from and follows the pointer by its offset, which skips motion so it never lags.
fn cell(app: AppId, slot: u8, held: Option<[f32; 2]>, theme: &Theme) -> El {
    let [x, y] = slot_origin(slot);
    let [dx, dy] = held.unwrap_or_default();
    let cell = col()
        .key(app.key())
        .role("button")
        .label(app.name())
        .absolute(x, y)
        .size(CELL[0], CELL[1])
        .items_center()
        .gap(LABEL_GAP)
        .offset(dx, dy)
        .child(icon(app, held.is_some()))
        .child(text(app.name()).font(LABEL).color(theme.label))
        .on_drag(move |home: &mut Home, drag: &mut Drag, tx: &mut Tx| {
            tx.animated();
            match drag.phase {
                Phase::Down => home.pick_up(app),
                Phase::Move => home.carry([drag.dx, drag.dy]),
                Phase::Up if drag.cancelled() => home.put_back(),
                Phase::Up => home.put_down(),
            }
        });
    if held.is_some() {
        cell.offset_motion(Anim::INSTANT)
    } else {
        cell
    }
}

fn icon(app: AppId, held: bool) -> El {
    let hue = (f32::from(app.0) * 137.5) % 360.0;
    let (lift_y, lift_blur, lift_alpha) = if held {
        (10.0, 24.0, 0.35)
    } else {
        (1.0, 4.0, 0.18)
    };
    el().size(ICON, ICON)
        .radius(ICON_RADIUS)
        .gradient(oklch(0.8, 0.13, hue), oklch(0.62, 0.17, hue))
        .shadow(lift_y, lift_blur, oklcha(0.0, 0.0, 0.0, lift_alpha))
        .scale(if held { HELD_SCALE } else { 1.0 })
        .center()
        .child(
            el().size(26.0, 26.0)
                .radius(13.0)
                .fill(oklcha(1.0, 0.0, 0.0, 0.85)),
        )
}

fn page_dots(theme: &Theme) -> El {
    let mut dots = row()
        .absolute(0.0, DOTS_TOP)
        .w(SCREEN[0])
        .h(8.0)
        .center()
        .gap(8.0);
    for page in 0..PAGES {
        let fill = if page == 0 {
            theme.dot_current
        } else {
            theme.dot
        };
        dots = dots.child(el().size(7.0, 7.0).radius(3.5).fill(fill));
    }
    dots
}

fn dock(home: &Home, theme: &Theme) -> El {
    let mut dock = row()
        .key("dock")
        .absolute(DOCK_INSET, DOCK_TOP)
        .size(DOCK[0], DOCK[1])
        .radius(DOCK_RADIUS)
        .fill(theme.dock)
        .border(1.0, theme.dock_edge)
        .padding(18.0)
        .items_center()
        .justify_between();
    for app in home.dock() {
        dock = dock.child(
            icon(app, false)
                .key(app.key())
                .role("button")
                .label(app.name()),
        );
    }
    dock
}
