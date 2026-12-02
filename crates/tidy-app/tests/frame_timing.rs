//! Times headless frames of the Home Screen while an icon is dragged across the grid, split into
//! the three stages a headless frame has:
//!
//! - `cpu_frame`: `Runtime::frame`, the CPU side (input handlers, view rebuild, diff, Taffy
//!   layout, spring tracks, instance list).
//! - `encode_submit`: `Renderer::render_runtime_to_offscreen`, CPU work to upload instances and
//!   glyphs, encode the render pass and the readback copy, and submit them.
//! - `gpu_readback`: `Offscreen::read`, the wait for the GPU to finish that work plus mapping and
//!   copying the pixels back. GPU execution and readback are not separable without timestamp
//!   queries, so they are reported together.
//!
//! No window or display is involved, so presentation and vsync are not measured.

mod common;

use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use common::Ui;
use rune::render::{Gpu, Offscreen, Renderer};
use tidy_app::demo::DemoPhone;
use tidy_app::view::WINDOW;

const SCALE: f32 = 2.0;
const WARMUP: usize = 30;
const FRAMES: usize = 300;

struct Stage {
    name: &'static str,
    samples: Vec<Duration>,
}

impl Stage {
    fn new(name: &'static str) -> Stage {
        Stage {
            name,
            samples: Vec::with_capacity(FRAMES),
        }
    }

    fn summary(&self) -> String {
        let mut sorted = self.samples.clone();
        sorted.sort();
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let total: Duration = sorted.iter().sum();
        let mean = ms(total) / f64::from(u32::try_from(sorted.len()).expect("frame count"));
        let p95 = ms(sorted[sorted.len() * 95 / 100]);
        let max = ms(*sorted.last().expect("samples"));
        format!(
            "{:<14} mean {mean:7.3} ms   p95 {p95:7.3} ms   max {max:7.3} ms",
            self.name
        )
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "window sizes are small positive point counts"
)]
fn pixels(points: f32) -> u32 {
    (points * SCALE).round() as u32
}

#[test]
fn headless_frame_time_while_dragging_an_icon() {
    let gpu = Gpu::headless();
    let info = gpu.adapter.get_info();
    let (wp, hp) = (pixels(WINDOW.0), pixels(WINDOW.1));
    let mut ui = Ui::scaled(DemoPhone::new(), false, SCALE);
    let mut renderer = Renderer::new(&gpu.device, rune::render::OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, wp, hp);
    ui.rt.frame(0.0);

    let [x0, y0] = ui.center_of("Notes 2");
    let [x1, y1] = ui.center_of("Podcast Plus");
    let (sweep_x, sweep_y) = (x1 - x0, y1 - y0);
    ui.rt.pointer_down(x0, y0);
    let rt = &mut ui.rt;

    let mut stages = [
        Stage::new("cpu_frame"),
        Stage::new("encode_submit"),
        Stage::new("gpu_readback"),
    ];
    let dt = 1.0 / 60.0;
    let mut step = 0.0f32;
    for frame in 0..WARMUP + FRAMES {
        let phase = (step / 120.0).fract();
        let along = if phase < 0.5 {
            phase * 2.0
        } else {
            2.0 - phase * 2.0
        };
        rt.pointer_move(x0 + sweep_x * along, y0 + sweep_y * along);
        step += 1.0;

        let t0 = Instant::now();
        rt.frame(dt);
        let t1 = Instant::now();
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, rt);
        let t2 = Instant::now();
        let rgba = target.read(&gpu.device);
        let t3 = Instant::now();
        assert_eq!(
            rgba.len(),
            usize::try_from(wp * hp * 4).expect("pixel count")
        );
        if frame >= WARMUP {
            stages[0].samples.push(t1 - t0);
            stages[1].samples.push(t2 - t1);
            stages[2].samples.push(t3 - t2);
        }
    }
    assert!(
        rt.state.carry().is_some(),
        "the icon is still held while frames are timed (a lift is 4 pt of travel)"
    );
    rt.pointer_up(x0, y0);

    let mut report = format!(
        "tidy headless frame timing: {FRAMES} frames after {WARMUP} warm-up, {wp}x{hp} px ({SCALE}x), icon dragged every frame\nadapter: {} ({:?}, {:?})\nprofile: {}\nos: {} {}\n",
        info.name,
        info.backend,
        info.device_type,
        if cfg!(debug_assertions) {
            "test (debug assertions, dependencies at opt-level 2)"
        } else {
            "optimized"
        },
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    for stage in &stages {
        writeln!(report, "{}", stage.summary()).expect("write report");
    }
    println!("{report}");
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../artifacts");
    std::fs::create_dir_all(&dir).expect("create artifacts/");
    std::fs::write(dir.join("frame-timing.txt"), report).expect("write frame-timing.txt");
}
