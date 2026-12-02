//! The phone: bezel, wallpaper, status bar, the tiles of [`World`], dock, folder panel and the
//! page switcher. Every tile is a direct child of the screen with a key of its own and an
//! absolute position, so a page turn or a reorder is one keyed move, and a held icon keeps its
//! element across pages.

use rune::{Anim, Color, Drag, El, Phase, TextStyle, Tx, col, el, oklch, oklcha, row, text};
use tidy_core::Shape;

use super::glyphs::{self, glyph};
use super::theme::Theme;
use super::world::{Body, Layer, Panel, Slot, World, world};
use crate::art::IconArt;
use crate::geo::{self, Rect};
use crate::state::Tidy;

const LABEL: TextStyle = TextStyle::new(9.5, 540.0);
const HELD_SCALE: f32 = 1.12;

fn tone(art: &IconArt, dark: bool) -> (Color, Color) {
    let light = if dark { art.light - 0.1 } else { art.light };
    (
        oklch(light + 0.04, 0.13, art.hue),
        oklch(light - 0.1, 0.17, art.hue_end),
    )
}

/// The art of an icon, `size` points square.
fn art_el(t: &Theme, art: &IconArt, size: f32, faded: bool) -> El {
    let (top, bottom) = tone(art, t.dark);
    let radius = size * 0.2237;
    let glow = el()
        .absolute(-size * 0.25, -size * 0.35)
        .size(size * 1.1, size * 1.1)
        .radius(size * 0.55)
        .fill(oklcha(1.0, 0.0, 0.0, 0.16));
    let mark = text(art.initials.to_string())
        .font(TextStyle::new(size * 0.35, 680.0))
        .color(oklcha(1.0, 0.0, 0.0, 0.94));
    let base = el()
        .size(size, size)
        .radius(radius)
        .continuous_corners()
        .clip_rounded(radius)
        .gradient(top, bottom)
        .border(0.75, oklcha(1.0, 0.0, 0.0, 0.28))
        .center()
        .child(glow)
        .child(mark);
    if faded { base.opacity(0.55) } else { base }
}

fn folder_el(t: &Theme, minis: &[IconArt]) -> El {
    let radius = geo::ICON * 0.2237;
    let pad = geo::ICON * 0.1;
    let gap = geo::ICON * 0.055;
    let cell = (geo::ICON - 2.0 * pad - 2.0 * gap) / 3.0;
    let mut f = el()
        .size(geo::ICON, geo::ICON)
        .radius(radius)
        .continuous_corners()
        .fill(t.glass)
        .border(0.75, t.glass_edge);
    for (i, art) in minis.iter().take(9).enumerate() {
        #[expect(clippy::cast_precision_loss, reason = "nine minis at most")]
        let (c, r) = ((i % 3) as f32, (i / 3) as f32);
        f = f.child(
            art_el(t, art, cell, false).absolute(pad + c * (cell + gap), pad + r * (cell + gap)),
        );
    }
    f
}

fn widget_el(t: &Theme, art: &IconArt, label: &str, rect: Rect, shape: Shape, stack: bool) -> El {
    let (top, bottom) = tone(art, t.dark);
    let kind = match shape {
        Shape::S1x1 => "",
        Shape::W2x2 => "Small",
        Shape::W4x2 => "Medium",
        Shape::W4x4 => "Large",
    };
    let caption = if stack {
        format!("Stack · {kind}")
    } else {
        format!("Widget · {kind}")
    };
    let radius = geo::ICON_RADIUS * 1.25;
    col()
        .size(rect.w, rect.h)
        .radius(radius)
        .continuous_corners()
        .clip_rounded(radius)
        .gradient(top.mix(Color::WHITE, 0.06), bottom)
        .border(0.75, oklcha(1.0, 0.0, 0.0, 0.25))
        .shadow(1.0, 4.0, oklcha(0.0, 0.0, 0.0, 0.16))
        .padding(12.0)
        .justify_between()
        .child(
            col()
                .gap(2.0)
                .child(
                    text(label.to_owned())
                        .font(TextStyle::new(12.0, 650.0))
                        .color(Color::WHITE),
                )
                .child(
                    text(caption)
                        .font(TextStyle::new(10.0, 500.0))
                        .color(oklcha(1.0, 0.0, 0.0, 0.7)),
                ),
        )
        .child(
            text(if stack { "2 widgets" } else { "21°" }.to_owned())
                .font(TextStyle::new(if stack { 12.0 } else { 34.0 }, 300.0))
                .color(Color::WHITE),
        )
}

/// One tile as an element. A draggable tile hands its drag to the editor.
fn tile_el(t: &Theme, s: &Slot, offset: &rune::Live<[f32; 2]>) -> El {
    let r = s.rect;
    let (key, id, grab) = (s.key.clone(), s.id.clone(), s.grab);
    let body = match &s.body {
        Body::Icon { art, faded } => art_el(t, art, geo::ICON, *faded),
        Body::Folder { minis } => folder_el(t, minis),
        Body::Widget {
            art, shape, stack, ..
        } => widget_el(t, art, &s.label, r, *shape, *stack),
        Body::Suggestions => el()
            .size(r.w, r.h)
            .radius(geo::ICON_RADIUS * 1.25)
            .fill(t.glass)
            .border(0.75, t.glass_edge)
            .center()
            .child(
                text("Suggestions")
                    .font(TextStyle::new(12.0, 600.0))
                    .color(t.label),
            ),
    };
    let wide = matches!(s.body, Body::Widget { .. } | Body::Suggestions);
    let mut tile = col()
        .key(key)
        .role("button")
        .label(s.label.clone())
        .absolute(r.x, r.y)
        .size(r.w, r.h)
        .items_center()
        .gap(geo::LABEL_GAP)
        .child(body);
    if s.captioned && !wide {
        tile = tile.child(
            text(s.label.clone())
                .font(LABEL)
                .color(t.label)
                .truncate()
                .max_w(r.w - 4.0),
        );
    }
    if s.held {
        tile = tile
            .scale(HELD_SCALE)
            .shadow(10.0 * geo::S, 26.0 * geo::S, oklcha(0.0, 0.0, 0.0, 0.4))
            .live_offset(offset)
            .offset_motion(Anim::INSTANT);
    } else if s.merge {
        tile = tile.scale(1.1);
    }
    if let Some(origin) = grab.filter(|_| !wide) {
        tile = tile.on_drag(move |app: &mut Tidy, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Down {
                tx.animated();
            }
            app.drag(&id, origin, d, tx);
        });
    }
    tile
}

fn status_bar(t: &Theme) -> El {
    let ink = t.label;
    let signal = (0..4).fold(row().gap(1.5 * geo::S).items_end(), |r, i| {
        #[expect(clippy::cast_precision_loss, reason = "four bars")]
        let h = (4.0 + i as f32 * 2.5) * geo::S;
        r.child(el().size(3.0 * geo::S, h).radius(1.0).fill(ink))
    });
    let battery = row()
        .size(24.0 * geo::S, 12.0 * geo::S)
        .radius(3.5 * geo::S)
        .border(1.0, ink.alpha(0.5))
        .padding(1.5 * geo::S)
        .child(el().w_full().h_full().radius(2.0 * geo::S).fill(ink));
    row()
        .absolute(0.0, 0.0)
        .size(geo::SCREEN_W, 52.0 * geo::S)
        .px(32.0 * geo::S)
        .pt(12.0 * geo::S)
        .items_center()
        .justify_between()
        .child(
            text("9:41")
                .font(TextStyle::new(17.0 * geo::S, 650.0))
                .color(ink),
        )
        .child(
            row()
                .gap(6.0 * geo::S)
                .items_center()
                .child(signal)
                .child(battery),
        )
}

fn island(t: &Theme) -> El {
    el().absolute((geo::SCREEN_W - 124.0 * geo::S) / 2.0, 11.0 * geo::S)
        .size(124.0 * geo::S, 36.0 * geo::S)
        .radius(18.0 * geo::S)
        .fill(t.bezel.mix(Color::BLACK, 0.8))
}

fn wallpaper(t: &Theme, screen: El) -> El {
    screen
        .gradient(t.wallpaper[0], t.wallpaper[1])
        .child(
            el().absolute(-geo::SCREEN_W * 0.3, -geo::SCREEN_H * 0.05)
                .size(geo::SCREEN_W * 1.1, geo::SCREEN_W * 1.1)
                .radius(geo::SCREEN_W * 0.55)
                .radial_gradient(
                    [0.5, 0.5],
                    geo::SCREEN_W * 0.55,
                    [(0.0, t.glow[0]), (1.0, t.glow[0].alpha(0.0))],
                ),
        )
        .child(
            el().absolute(geo::SCREEN_W * 0.1, geo::SCREEN_H * 0.45)
                .size(geo::SCREEN_W * 1.2, geo::SCREEN_W * 1.2)
                .radius(geo::SCREEN_W * 0.6)
                .radial_gradient(
                    [0.5, 0.5],
                    geo::SCREEN_W * 0.6,
                    [(0.0, t.glow[1]), (1.0, t.glow[1].alpha(0.0))],
                ),
        )
}

fn dock_el(t: &Theme) -> El {
    let r = geo::dock_rect();
    el().key("dock")
        .absolute(r.x, r.y)
        .size(r.w, r.h)
        .radius(geo::DOCK_RADIUS)
        .continuous_corners()
        .backdrop_blur(16.0)
        .fill(t.glass)
        .border(0.75, t.glass_edge)
}

fn screen_dots(t: &Theme, count: usize, current: usize) -> El {
    let mut dots = row()
        .absolute(0.0, geo::DOTS_Y)
        .w(geo::SCREEN_W)
        .h(8.0)
        .center()
        .gap(7.0 * geo::S);
    for i in 0..count {
        let fill = if i == current {
            t.label
        } else {
            t.label.alpha(0.4)
        };
        dots = dots.child(el().size(7.0 * geo::S, 7.0 * geo::S).radius(4.0).fill(fill));
    }
    dots
}

fn panel_els(t: &Theme, p: &Panel) -> (El, El) {
    let scrim = el()
        .key("folder-scrim")
        .absolute(0.0, 0.0)
        .size(geo::SCREEN_W, geo::SCREEN_H)
        .fill(if p.faded {
            Color::TRANSPARENT
        } else {
            oklcha(0.0, 0.0, 0.0, 0.3)
        })
        .on_press(|app: &mut Tidy| app.close_folder());
    let panel = el()
        .key("folder-panel")
        .absolute(p.rect.x, p.rect.y)
        .size(p.rect.w, p.rect.h)
        .radius(geo::PANEL_RADIUS)
        .continuous_corners()
        .backdrop_blur(26.0)
        .fill(if t.dark {
            oklcha(0.3, 0.01, 270.0, 0.62)
        } else {
            oklcha(0.95, 0.005, 265.0, 0.55)
        })
        .border(0.75, t.glass_edge)
        .opacity(if p.faded { 0.0 } else { 1.0 })
        .child(
            row()
                .absolute(0.0, 14.0 * geo::S)
                .w(p.rect.w)
                .center()
                .child(
                    text(p.title.clone())
                        .font(TextStyle::new(16.0 * geo::S + 2.0, 650.0))
                        .color(t.label),
                ),
        );
    (scrim, panel)
}

fn screen(t: &Theme, tidy: &Tidy, w: &World) -> El {
    let mut s = wallpaper(
        t,
        el().key("screen")
            .size(geo::SCREEN_W, geo::SCREEN_H)
            .radius(geo::SCREEN_RADIUS)
            .continuous_corners()
            .clip_rounded(geo::SCREEN_RADIUS),
    )
    .child(status_bar(t))
    .child(island(t))
    .child(screen_dots(t, w.pages, w.page))
    .child(dock_el(t));
    if let Some(g) = w.ghost {
        s = s.child(
            el().key("ghost")
                .absolute(g.x, g.y)
                .size(g.w, g.h)
                .radius(if g.w > geo::ICON + 1.0 {
                    geo::ICON_RADIUS * 1.25
                } else {
                    geo::ICON_RADIUS
                })
                .fill(oklcha(1.0, 0.0, 0.0, 0.2))
                .border(1.0, oklcha(1.0, 0.0, 0.0, 0.35)),
        );
    }
    for layer in [Layer::Screen, Layer::Panel, Layer::Held] {
        if layer == Layer::Panel
            && let Some(p) = &w.panel
        {
            let (scrim, panel) = panel_els(t, p);
            s = s.child(scrim).child(panel);
        }
        for slot in w.slots.iter().filter(|s| s.layer == layer) {
            s = s.child(tile_el(t, slot, tidy.offset()));
        }
    }
    s
}

/// One switcher dot, with the generous hit area a drag aims at.
fn switch_dot(t: &Theme, tidy: &Tidy, w: &World, i: usize) -> El {
    let [cx, cy] = geo::dot_center(i, w.dots);
    let is_new = i >= w.pages;
    let current = i == w.page && !is_new;
    let aimed = w.aimed_dot == Some(i);
    let (key, label) = if is_new {
        ("dot-new".to_owned(), "New page".to_owned())
    } else {
        (format!("dot-{i}"), format!("Page {}", i + 1))
    };
    let mark = if is_new {
        glyph(
            glyphs::PLUS,
            10.0,
            1.6,
            if aimed { t.accent } else { t.text_secondary },
        )
    } else {
        el().size(geo::DOT, geo::DOT)
            .radius(geo::DOT / 2.0)
            .fill(if current { t.text } else { t.text_tertiary })
            .scale(if aimed { 1.5 } else { 1.0 })
    };
    let _ = tidy;
    let dot = row()
        .key(key)
        .role("button")
        .label(label)
        .absolute(
            cx + geo::BEZEL - geo::DOT_HIT / 2.0,
            cy + geo::BEZEL - geo::DOT_HIT / 2.0,
        )
        .size(geo::DOT_HIT, geo::DOT_HIT)
        .center()
        .child(mark);
    if is_new {
        dot
    } else {
        dot.on_press(move |app: &mut Tidy| app.set_page(i))
    }
}

/// The phone with its page switcher and the notice under it.
#[must_use]
pub fn stage(t: &Theme, tidy: &Tidy) -> El {
    let w = world(tidy);
    let frame = el()
        .key("phone")
        .size(geo::PHONE_W, geo::PHONE_H)
        .padding(geo::BEZEL)
        .radius(geo::PHONE_RADIUS)
        .continuous_corners()
        .fill(t.bezel)
        .border(2.0, t.frame)
        .shadow(24.0, 60.0, t.shadow)
        .child(screen(t, tidy, &w));
    let mut switcher = el()
        .key("switcher")
        .absolute(0.0, 0.0)
        .size(geo::PHONE_W, geo::PHONE_H + geo::SWITCH_GAP + geo::SWITCH_H);
    for i in 0..w.dots {
        switcher = switcher.child(switch_dot(t, tidy, &w, i));
    }
    let notice = tidy.notice().map(|text_| {
        row()
            .key("notice")
            .absolute(0.0, geo::PHONE_H + geo::SWITCH_GAP + geo::SWITCH_H + 10.0)
            .w(geo::PHONE_W)
            .center()
            .child(
                row()
                    .px(12.0)
                    .h(26.0)
                    .radius(13.0)
                    .fill(t.card)
                    .border(1.0, t.separator)
                    .shadow(2.0, 8.0, t.shadow.alpha(0.2))
                    .items_center()
                    .gap(6.0)
                    .child(glyph(glyphs::INFO, 13.0, 1.6, t.warning))
                    .child(
                        text(text_.to_owned())
                            .font(TextStyle::new(12.0, 520.0))
                            .color(t.text),
                    ),
            )
    });
    let mut stage = el()
        .key("stage")
        .size(
            geo::PHONE_W,
            geo::PHONE_H + geo::SWITCH_GAP + geo::SWITCH_H + 46.0,
        )
        .child(frame)
        .child(switcher);
    if let Some(n) = notice {
        stage = stage.child(n);
    }
    stage
}
