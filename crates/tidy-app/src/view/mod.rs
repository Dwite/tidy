//! The window: sidebar, canvas with the phone, inspector, and the approval sheet over them.
//!
//! macOS layout: a translucent sidebar on the left, the toolbar and canvas in the middle, the
//! change list on the right.

mod approval;
mod chat;
mod controls;
mod glyphs;
mod inspector;
mod marks;
mod phone;
mod request;
mod sidebar;
mod theme;
mod toolbar;
pub mod world;

use rune::{
    App, AppSpec, ColorScheme, Cx, El, Key, KeyEvent, Titlebar, Tx, WindowOptions, col, el, row,
};

pub use theme::Theme;

use crate::state::Tidy;

/// The window's default size, in points.
pub const WINDOW: (f32, f32) = (1180.0, 860.0);
/// The smallest the window shrinks to: the phone and both panes still fit.
pub const MIN_WINDOW: (f32, f32) = (980.0, 780.0);

fn canvas(t: &Theme, tidy: &Tidy) -> El {
    col()
        .key("canvas")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(t.canvas)
        .center()
        .child(el().absolute(0.0, 0.0).w_full().h(420.0).radial_gradient(
            [0.5, 0.0],
            520.0,
            [(0.0, t.canvas_glow), (1.0, t.canvas_glow.alpha(0.0))],
        ))
        .child(phone::stage(t, tidy))
        .children(marks::options(t, tidy))
}

/// The whole view.
#[must_use]
pub fn view(tidy: &Tidy, cx: &mut Cx<Tidy>) -> El {
    let t = Theme::new(cx.system_dark());
    let main = col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(toolbar::toolbar(&t, tidy))
        .child(controls::rule(&t, false))
        .child(
            row()
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .child(canvas(&t, tidy))
                .child(controls::rule(&t, true))
                .child(if tidy.chat_open() {
                    chat::panel(&t, tidy)
                } else {
                    inspector::inspector(&t, tidy)
                }),
        );
    let mut root = row()
        .key("root")
        .w_full()
        .h_full()
        .fill(t.window)
        .on_window_focus(|app: &mut Tidy, focused, _tx: &mut Tx| app.set_window_active(focused))
        .child(sidebar::sidebar(&t, tidy))
        .child(sidebar::divider(&t))
        .child(main);
    if let Some(sheet) = approval::approval(&t, tidy) {
        root = root.child(sheet);
    }
    root
}

/// Cmd-Z and Shift-Cmd-Z, and the arrow keys between pages.
fn on_key(tidy: &mut Tidy, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.is_command('z') && ev.mods.shift {
        tidy.redo();
        return true;
    }
    if ev.is_command('z') {
        if !(tidy.marks().tool().marks() && tidy.undo_mark()) {
            tidy.undo();
        }
        return true;
    }
    match ev.key {
        Key::Left if !ev.mods.cmd => {
            tidy.turn_page(tidy.page().saturating_sub(1), tx);
            true
        }
        Key::Right if !ev.mods.cmd => {
            tidy.turn_page(tidy.page() + 1, tx);
            true
        }
        _ => false,
    }
}

fn setup(tidy: &mut Tidy, waker: rune::Waker) {
    tidy.enable_chat(crate::chat::ChatSetup::production());
    tidy.set_waker(waker);
}

fn poll(tidy: &mut Tidy, now: f64, tx: &mut Tx) -> bool {
    tidy.poll(now, tx)
}

/// The app spec, for the window and for headless tests.
#[must_use]
pub fn spec() -> AppSpec<Tidy> {
    AppSpec {
        min_size: Some(MIN_WINDOW),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        scenes: crate::scenes::SCENES,
        // macOS draws the system font (SF, a hidden family Rune reads from the system folder). Where
        // it is absent the text falls back to the bundled Inter.
        families: (".SF NS, Inter", "ui-monospace"),
        ..AppSpec::new("tidy", WINDOW, Tidy::default, view)
    }
}

/// The app with the macOS window: a transparent title bar over a translucent sidebar.
#[must_use]
pub fn app() -> App<Tidy> {
    App::new(spec())
        .color_scheme(ColorScheme::System)
        .titlebar(Titlebar::new(toolbar::HEIGHT))
        .window_options(WindowOptions {
            transparent: true,
            ..WindowOptions::default()
        })
}
