//! A headless window on the Demo phone, with the helpers the UI tests share. Synthetic data only.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{ElementInfo, Env, Key, KeyEvent, Mods, Runtime};
use tidy_app::demo::DemoPhone;
use tidy_app::engine::{Backend, Pace, demo_config};
use tidy_app::state::Tidy;
use tidy_app::view::{WINDOW, spec};

pub struct Ui {
    pub rt: Runtime<Tidy>,
    pub phone: Arc<DemoPhone>,
}

impl Ui {
    pub fn new() -> Self {
        Self::on(DemoPhone::new(), false)
    }

    pub fn on(phone: DemoPhone, dark: bool) -> Self {
        Self::scaled(phone, dark, 1.0)
    }

    pub fn scaled(phone: DemoPhone, dark: bool, scale: f32) -> Self {
        Self::paced(phone, dark, scale, Pace::Instant)
    }

    /// The Demo app with the Demo's settle window (two reads over 6 s) on an engine clock at
    /// `pace`: `Instant` runs the window with no real waits, in the same order.
    pub fn paced(phone: DemoPhone, dark: bool, scale: f32, pace: Pace) -> Self {
        // Bundled fonts only, so text measures the same on every host. A run that wants the
        // system font for its pictures sets TIDY_SYSTEM_FONTS.
        rune::text::set_system_fonts(std::env::var_os("TIDY_SYSTEM_FONTS").is_some());
        let phone = Arc::new(phone);
        let mut rt = rune::App::new(spec()).headless_runtime(WINDOW, Env::new(dark, scale));
        rt.state = Tidy::on(Backend::Demo(phone.clone()), &demo_config(), pace);
        rt.frame(0.0);
        Self { rt, phone }
    }

    /// Advance `n` frames of a 60th of a second.
    pub fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.rt.frame(1.0 / 60.0);
        }
    }

    pub fn settle(&mut self) {
        self.frames(90);
    }

    pub fn element(&self, key: &str) -> Option<ElementInfo> {
        self.rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
    }

    pub fn has(&self, key: &str) -> bool {
        self.element(key).is_some()
    }

    /// The element with this accessibility label and role `button`.
    pub fn button(&self, label: &str) -> Option<ElementInfo> {
        self.rt
            .elements()
            .into_iter()
            .find(|e| e.role == "button" && e.label.as_deref() == Some(label) && !e.exiting)
    }

    pub fn center(&self, key: &str) -> [f32; 2] {
        let e = self
            .element(key)
            .unwrap_or_else(|| panic!("no element keyed {key}"));
        [e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0]
    }

    pub fn center_of(&self, label: &str) -> [f32; 2] {
        let e = self
            .button(label)
            .unwrap_or_else(|| panic!("no button labelled {label}"));
        [e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0]
    }

    pub fn click(&mut self, key: &str) {
        let [x, y] = self.center(key);
        self.rt.pointer_down(x, y);
        self.rt.frame(0.0);
        self.rt.pointer_up(x, y);
        self.frames(3);
    }

    /// Press on `from`, move to `to` in `steps` frames of 120 Hz, then wait `hold` seconds.
    pub fn drag_to(&mut self, from: [f32; 2], to: [f32; 2], steps: usize, hold: f32) {
        self.rt.pointer_down(from[0], from[1]);
        self.rt.frame(0.0);
        #[expect(clippy::cast_precision_loss, reason = "a test's step count")]
        for i in 1..=steps {
            let k = i as f32 / steps as f32;
            self.rt.pointer_move(
                from[0] + (to[0] - from[0]) * k,
                from[1] + (to[1] - from[1]) * k,
            );
            self.rt.frame(1.0 / 120.0);
        }
        let mut waited = 0.0;
        while waited < hold {
            self.rt.frame(0.1);
            waited += 0.1;
        }
    }

    pub fn drop_at(&mut self, at: [f32; 2]) {
        self.rt.pointer_up(at[0], at[1]);
        self.settle();
    }

    /// An arrow key, Left or Right, with no modifier.
    pub fn arrow(&mut self, key: Key) {
        self.rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        self.rt.frame(1.0 / 120.0);
    }

    pub fn key(&mut self, c: char, shift: bool) {
        self.rt.key(KeyEvent {
            key: Key::Command(c),
            mods: Mods {
                cmd: true,
                shift,
                ..Mods::default()
            },
        });
        self.frames(3);
    }

    /// Escape, as a person presses it to dismiss a sheet.
    pub fn escape(&mut self) {
        self.rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        self.frames(3);
    }

    /// Frames, with real time passing, until `done` or thirty seconds.
    pub fn wait(&mut self, what: &str, done: impl Fn(&Tidy) -> bool) {
        let t0 = Instant::now();
        while !done(&self.rt.state) {
            assert!(t0.elapsed() < Duration::from_secs(30), "timed out: {what}");
            self.rt.frame(1.0 / 60.0);
            std::thread::sleep(Duration::from_millis(4));
        }
        self.frames(30);
    }

    pub fn edit(&mut self, f: impl FnOnce(&mut Tidy)) {
        self.rt.update(|s, _| f(s));
        self.frames(3);
    }

    /// The text of the elements keyed `change-0`, `change-1`, ... in the inspector.
    pub fn change_texts(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let Some(e) = self.element(&format!("change-{i}")) else {
                break;
            };
            out.push(e.label.unwrap_or_default());
        }
        out
    }
}

/// The verdict of the ended sheet, if it shows one.
pub fn verdict(ui: &Ui) -> Option<tidy_app::sheet::Verdict> {
    match ui.rt.state.sheet() {
        tidy_app::sheet::Sheet::Done(f) => Some(f.verdict),
        _ => None,
    }
}

/// Page 1 of the phone in reverse order, packed from the first cell: a state nobody wrote.
pub fn reverse_first_page(dev: &mut tidy_sim::SimDevice) {
    if let Some(page) = dev.state_mut().pages.get_mut(0) {
        page.slots.reverse();
        for (i, slot) in page.slots.iter_mut().enumerate() {
            slot.cell = u8::try_from(i).unwrap_or(0);
        }
    }
}

/// The first two icons of page 1 swap places: a person moved them on the phone.
pub fn swap_first_two(dev: &mut tidy_sim::SimDevice) {
    if let Some(page) = dev.state_mut().pages.get_mut(0) {
        page.slots.swap(0, 1);
        let (a, b) = (page.slots[0].cell, page.slots[1].cell);
        page.slots[0].cell = b;
        page.slots[1].cell = a;
    }
}

/// Move the first `n` icons of page 1 to the front of page 3, one edit each.
pub fn move_many(tidy: &mut Tidy, n: usize) {
    for _ in 0..n {
        let Some(item) = tidy.draft().pages()[0]
            .tiles()
            .iter()
            .find_map(|t| match t {
                tidy_core::Tile::Icon(i) => Some(i.id().clone()),
                _ => None,
            })
        else {
            return;
        };
        let target = tidy.draft().pages()[2].key();
        tidy.edit(|s| {
            let _ = s.move_item(
                &item,
                tidy_core::Place {
                    container: tidy_core::Container::Page(target),
                    index: 0,
                },
            );
        });
    }
}

/// A Demo phone where only the dock's first app is installed: every other app on the Home
/// Screen is one the phone would drop, so a review lists a long run of refusals.
pub fn phone_missing_apps() -> DemoPhone {
    let mut state = tidy_app::demo::seed();
    let keep = state.apps.keys().next().cloned();
    state.apps.retain(|k, _| Some(k) == keep.as_ref());
    DemoPhone::with_state(state, tidy_sim::Quirks::ios27_2())
}

/// Whether the element `key` lies inside the window, top to bottom.
pub fn on_screen(ui: &Ui, key: &str) -> bool {
    ui.element(key)
        .is_some_and(|e| e.rect[1] >= 0.0 && e.rect[1] + e.rect[3] <= WINDOW.1)
}
