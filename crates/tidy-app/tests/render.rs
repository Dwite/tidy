//! Renders the screens the app is judged by to PNG, on the headless GPU, into `artifacts/` (or
//! the folder `TIDY_SHOTS` names). The element-tree tests in `ui.rs` are the checks; these
//! pictures are the secondary evidence, and CI uploads them. Nothing here is committed.

mod common;

use std::path::PathBuf;

use common::{Ui, reverse_first_page};
use rune::render::{Gpu, Offscreen, Renderer, write_png};
use tidy_app::demo::DemoPhone;
use tidy_app::engine::Pace;
use tidy_app::sheet::Sheet;
use tidy_app::view::WINDOW;

const SCALE: f32 = 2.0;

fn out_dir() -> PathBuf {
    let dir = std::env::var_os("TIDY_SHOTS").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../artifacts"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&dir).expect("create the shots folder");
    dir.canonicalize().expect("the shots folder path")
}

struct Camera {
    gpu: Gpu,
    renderer: Renderer,
    target: Offscreen,
    dir: PathBuf,
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "window sizes are small positive point counts"
)]
fn pixels(points: f32) -> u32 {
    (points * SCALE).round() as u32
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

    fn shoot(&mut self, ui: &mut Ui, name: &str) {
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
        assert!(
            rgba.chunks(4).any(|p| p[..3] != rgba[..3]),
            "{name} is not one flat colour"
        );
        write_png(&self.dir.join(format!("{name}.png")), w, h, &rgba).expect("write the png");
    }
}

#[test]
fn the_screens_render() {
    let mut cam = Camera::new();

    let mut light = Ui::scaled(DemoPhone::new(), false, SCALE);
    cam.shoot(&mut light, "editor-light");
    let mut dark = Ui::scaled(DemoPhone::new(), true, SCALE);
    cam.shoot(&mut dark, "editor-dark");

    let mut drag = Ui::scaled(DemoPhone::new(), false, SCALE);
    let from = drag.center_of("Notes 2");
    let to = drag.center_of("Photo Roll");
    let to = [to[0] + 70.0, to[1] + 6.0];
    drag.drag_to(from, to, 30, 0.0);
    drag.frames(40);
    cam.shoot(&mut drag, "mid-drag-light");
    drag.drop_at(to);

    for (dark, theme) in [(false, "light"), (true, "dark")] {
        // Real time, so the shot of the apply in flight catches it in flight.
        let mut changes = Ui::paced(DemoPhone::new(), dark, SCALE, Pace::real());
        changes.edit(tidy_app::scenes::edited);
        changes.settle();
        cam.shoot(&mut changes, &format!("change-list-{theme}"));
        changes.click("review");
        changes.settle();
        cam.shoot(&mut changes, &format!("approval-sheet-{theme}"));
        changes.click("apply");
        changes.frames(30);
        cam.shoot(&mut changes, &format!("applying-{theme}"));
        changes.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
        changes.settle();
        cam.shoot(&mut changes, &format!("apply-result-{theme}"));

        let mut hurt = Ui::scaled(DemoPhone::new(), dark, SCALE);
        hurt.edit(tidy_app::scenes::edited);
        hurt.phone.interfere_after_send(reverse_first_page);
        hurt.click("review");
        hurt.click("apply");
        hurt.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
        hurt.settle();
        cam.shoot(&mut hurt, &format!("recovery-required-{theme}"));
        hurt.click("keep-current");
        hurt.settle();
        cam.shoot(&mut hurt, &format!("restore-offer-kept-{theme}"));

        let mut refused = Ui::scaled(common::phone_missing_apps(), dark, SCALE);
        refused.edit(tidy_app::scenes::edited);
        refused.click("review");
        refused.settle();
        cam.shoot(&mut refused, &format!("refusals-long-{theme}"));

        let mut long = Ui::scaled(DemoPhone::new(), dark, SCALE);
        long.edit(|s| common::move_many(s, 10));
        long.phone.interfere_after_send(reverse_first_page);
        long.click("review");
        long.click("apply");
        long.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
        long.settle();
        cam.shoot(&mut long, &format!("overflow-collapsed-{theme}"));
        let more = ["difference-more", "lost-more"]
            .into_iter()
            .find(|k| long.has(k))
            .expect("an overflow row");
        long.click(more);
        long.settle();
        cam.shoot(&mut long, &format!("overflow-expanded-{theme}"));

        let mut moved = Ui::scaled(DemoPhone::new(), dark, SCALE);
        moved.edit(tidy_app::scenes::edited);
        moved.phone.interfere_after_send(reverse_first_page);
        moved.click("review");
        moved.click("apply");
        moved.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
        moved.escape();
        moved.phone.edit(common::swap_first_two);
        moved.rt.update(|s, _| s.check_phone());
        moved.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
        moved.settle();
        cam.shoot(&mut moved, &format!("restore-offer-moved-{theme}"));

        // Review r3 of PR 16: a result and the latest read, apart.
        let mut after = common::needs_attention_on(dark, SCALE);
        after
            .phone
            .interfere_after_send_reads(2, common::swap_first_two);
        after.click("restore");
        after.wait("the restore ends", |s| matches!(s.sheet(), Sheet::Done(_)));
        after.settle();
        cam.shoot(&mut after, &format!("restore-moved-on-{theme}"));

        let mut grid = common::unconfirmed_on(common::exact_phone(), dark, SCALE);
        grid.phone.speak_again();
        grid.phone
            .interfere_after_reads(2, |d| common::set_columns(d, 5));
        grid.click("check-phone");
        grid.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
        grid.settle();
        cam.shoot(&mut grid, &format!("check-grid-moved-on-{theme}"));

        let mut unread = common::unconfirmed_on(common::exact_phone(), dark, SCALE);
        unread.phone.speak_again();
        unread.phone.fail_read(3);
        unread.click("check-phone");
        unread.wait("the check ends", |s| matches!(s.sheet(), Sheet::Done(_)));
        unread.settle();
        cam.shoot(&mut unread, &format!("check-unconfirmed-{theme}"));

        review_r4(&mut cam, dark, theme);
    }
}

fn review_r4(cam: &mut Camera, dark: bool, theme: &str) {
    // Review r4 of PR 16: an offer over a metadata change lists it, and a verified result
    // names what its read did not check.
    let mut meta = Ui::scaled(common::exact_phone(), dark, SCALE);
    meta.edit(|t| common::move_many(t, 1));
    meta.phone.interfere_after_send(|d| {
        d.state_mut().dock[0]
            .raw
            .insert("bundleVersion".to_owned(), "99.9".into());
    });
    meta.click("review");
    meta.click("apply");
    meta.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    meta.settle();
    cam.shoot(&mut meta, &format!("offer-metadata-{theme}"));

    let mut verified = Ui::scaled(common::exact_phone(), dark, SCALE);
    verified.edit(tidy_app::scenes::edited);
    verified.click("review");
    verified.click("apply");
    verified.wait("the apply ends", |s| matches!(s.sheet(), Sheet::Done(_)));
    verified.settle();
    cam.shoot(&mut verified, &format!("apply-verified-{theme}"));
}
