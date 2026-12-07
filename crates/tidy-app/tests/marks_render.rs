//! Renders the mark overlays to PNG on the headless GPU, into `artifacts/` (or the folder
//! `TIDY_SHOTS` names), and compares them: each overlay must change the pixels of the phone's
//! screen, and the person's marks, the assistant's and a freehand line must not look alike. The
//! element-tree checks in `marks.rs` are the primary tests; these pictures are the second
//! evidence, and CI uploads them. Nothing here is committed.

// Tests read best with `a, b, c, x, y` names, and cast pixel counts.
#![allow(
    clippy::many_single_char_names,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]

mod common;

use std::path::PathBuf;

use common::Ui;
use rune::render::{Gpu, Offscreen, Renderer, write_png};
use tidy_app::demo::DemoPhone;
use tidy_app::geo;
use tidy_app::view::WINDOW;
use tidy_core::annot::{Anchor, AnnotationKind, GridPt, Stroke};
use tidy_core::{Surface, Tone};

const SCALE: f32 = 2.0;

fn out_dir() -> PathBuf {
    let dir = std::env::var_os("TIDY_SHOTS").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../artifacts"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&dir).expect("create the shots folder");
    dir.canonicalize().expect("the shots folder path")
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "window sizes are small positive point counts"
)]
fn pixels(points: f32) -> u32 {
    (points * SCALE).round() as u32
}

struct Shot {
    rgba: Vec<u8>,
    width: usize,
}

struct Camera {
    gpu: Gpu,
    renderer: Renderer,
    target: Offscreen,
    dir: PathBuf,
}

impl Camera {
    fn new() -> Self {
        let gpu = Gpu::headless();
        let renderer = Renderer::new(&gpu.device, rune::render::OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, pixels(WINDOW.0), pixels(WINDOW.1));
        Self {
            gpu,
            renderer,
            target,
            dir: out_dir(),
        }
    }

    fn shoot(&mut self, ui: &mut Ui, name: &str) -> Shot {
        ui.rt.frame(0.0);
        self.renderer.render_runtime_to_offscreen(
            &self.gpu.device,
            &self.gpu.queue,
            &self.target,
            &mut ui.rt,
        );
        let rgba = self.target.read(&self.gpu.device);
        let (w, h) = (pixels(WINDOW.0), pixels(WINDOW.1));
        assert_eq!(rgba.len(), usize::try_from(w * h * 4).expect("pixel count"));
        write_png(&self.dir.join(format!("{name}.png")), w, h, &rgba).expect("write the png");
        Shot {
            rgba,
            width: usize::try_from(w).expect("width"),
        }
    }
}

/// How many pixels inside the phone's screen differ by more than noise between two shots.
fn changed(ui: &Ui, a: &Shot, b: &Shot) -> usize {
    let s = ui.element("screen").expect("the screen").rect;
    let (x0, y0) = ((s[0] * SCALE) as usize, (s[1] * SCALE) as usize);
    let (x1, y1) = (
        ((s[0] + s[2]) * SCALE) as usize,
        ((s[1] + s[3]) * SCALE) as usize,
    );
    let mut n = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = (y * a.width + x) * 4;
            let d: i32 = (0..3)
                .map(|k| (i32::from(a.rgba[i + k]) - i32::from(b.rgba[i + k])).abs())
                .sum();
            if d > 24 {
                n += 1;
            }
        }
    }
    n
}

fn screen_point(ui: &Ui, p: [f32; 2]) -> [f32; 2] {
    let s = ui.element("screen").expect("screen").rect;
    [s[0] + p[0], s[1] + p[1]]
}

fn click(ui: &mut Ui, at: [f32; 2]) {
    ui.rt.pointer_down(at[0], at[1]);
    ui.rt.frame(0.0);
    ui.rt.pointer_up(at[0], at[1]);
    ui.frames(3);
}

fn draw(ui: &mut Ui, points: &[[f32; 2]]) {
    ui.rt.pointer_down(points[0][0], points[0][1]);
    ui.rt.frame(0.0);
    for pair in points.windows(2) {
        for i in 1..=10u8 {
            let k = f32::from(i) / 10.0;
            ui.rt.pointer_move(
                pair[0][0] + (pair[1][0] - pair[0][0]) * k,
                pair[0][1] + (pair[1][1] - pair[0][1]) * k,
            );
            ui.rt.frame(1.0 / 120.0);
        }
    }
    let last = points[points.len() - 1];
    ui.rt.pointer_up(last[0], last[1]);
    ui.frames(30);
}

fn cell(i: u8) -> [f32; 2] {
    geo::icon_rect(geo::tile_rect(i, geo::COLS)).center()
}

fn user_marks(ui: &mut Ui) {
    ui.click("tool-mark");
    let a = ui.center_of("Notes 2");
    click(ui, a);
    ui.click("tone-keep");
    let b = ui.center_of("Maps Atlas");
    click(ui, b);
    ui.click("tone-move");
    let (from, to) = (cell(8), cell(13));
    draw(
        ui,
        &[
            screen_point(ui, [from[0] - 14.0, from[1] - 14.0]),
            screen_point(ui, [to[0] + 14.0, to[1] + 14.0]),
        ],
    );
    ui.click("tool-arrange");
}

fn assistant_marks(ui: &mut Ui) {
    let layout = ui.rt.state.draft().clone();
    let tiles = layout.pages()[0].tiles();
    let (a, b, c) = (tiles[2].id(), tiles[3].id(), tiles[6].id());
    let page = Surface::Page(layout.pages()[0].key());
    ui.edit(|t| {
        let mut add = |kind| {
            t.add_assistant_mark(kind, None).expect("a mark");
        };
        add(AnnotationKind::Item {
            item: a.clone(),
            note: None,
            tone: Tone::Move,
        });
        add(AnnotationKind::Arrow {
            from: Anchor::Item(a),
            to: Anchor::Item(b.clone()),
            note: None,
        });
        add(AnnotationKind::Item {
            item: c,
            note: None,
            tone: Tone::Keep,
        });
        let pts: Vec<GridPt> = [(0.4, 3.2), (1.5, 3.8), (2.6, 3.2), (3.6, 3.8)]
            .into_iter()
            .map(|(x, y)| GridPt::new(x, y).expect("a point"))
            .collect();
        add(AnnotationKind::Stroke(
            Stroke::new(page, &pts, false).expect("a stroke"),
        ));
    });
    ui.frames(30);
}

fn freehand(ui: &mut Ui) {
    ui.click("tool-pen");
    let wave = [cell(0), cell(1), cell(5), cell(6), cell(10)]
        .map(|p| screen_point(ui, [p[0] + 6.0, p[1] - 6.0]));
    draw(ui, &wave);
    let (a, d) = (cell(12), cell(21));
    let (cw, ch) = (geo::PITCH_X, geo::PITCH_Y);
    let (x0, y0, x1, y1) = (
        a[0] - 0.45 * cw,
        a[1] - 0.45 * ch,
        d[0] + 0.45 * cw,
        d[1] + 0.45 * ch,
    );
    let lasso =
        [[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0 + 3.0]].map(|p| screen_point(ui, p));
    draw(ui, &lasso);
    ui.click("tool-arrange");
}

#[test]
fn the_mark_overlays_render_and_differ() {
    let mut cam = Camera::new();
    for (dark, theme) in [(false, "light"), (true, "dark")] {
        let mut base = Ui::scaled(DemoPhone::new(), dark, SCALE);
        let plain = cam.shoot(&mut base, &format!("marks-none-{theme}"));

        let mut u = Ui::scaled(DemoPhone::new(), dark, SCALE);
        user_marks(&mut u);
        let yours = cam.shoot(&mut u, &format!("marks-user-{theme}"));

        let mut a = Ui::scaled(DemoPhone::new(), dark, SCALE);
        assistant_marks(&mut a);
        let theirs = cam.shoot(&mut a, &format!("marks-assistant-{theme}"));

        let mut f = Ui::scaled(DemoPhone::new(), dark, SCALE);
        freehand(&mut f);
        let drawn = cam.shoot(&mut f, &format!("marks-freehand-{theme}"));

        // In the Mark tool with the options bar.
        let mut o = Ui::scaled(DemoPhone::new(), dark, SCALE);
        o.click("tool-mark");
        let bar = cam.shoot(&mut o, &format!("marks-palette-{theme}"));

        assert!(
            changed(&u, &plain, &yours) > 1500,
            "{theme}: your marks draw"
        );
        assert!(
            changed(&a, &plain, &theirs) > 1500,
            "{theme}: the assistant's marks draw"
        );
        assert!(changed(&f, &plain, &drawn) > 1500, "{theme}: the pen draws");
        assert!(
            changed(&u, &yours, &theirs) > 1500 && changed(&u, &theirs, &drawn) > 1500,
            "{theme}: the three overlays do not look alike"
        );
        // The palette sits above the phone and over the canvas, not on its screen.
        let moved = bar
            .rgba
            .iter()
            .zip(&plain.rgba)
            .filter(|(x, y)| x != y)
            .count();
        assert!(moved > 2000, "{theme}: the options bar draws");
    }
}
