//! A headless window on the Demo phone, with the helpers the UI tests share. Synthetic data only.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{ElementInfo, Env, Key, KeyEvent, Mods, Runtime};
use tidy_app::demo::DemoPhone;
use tidy_app::engine::{Backend, Pace, demo_config};
use tidy_app::state::Tidy;
use tidy_app::view::{WINDOW, spec};
use tidy_engine::MemStore;

pub struct Ui {
    pub rt: Runtime<Tidy>,
    pub phone: Arc<DemoPhone>,
    /// The engine's journals, lock and pin book, shared with the engine thread.
    pub store: MemStore,
    /// The window's size in points.
    pub size: (f32, f32),
}

/// The engine clock of headless tests: tokio's paused clock, which jumps to the next timer
/// whenever the engine waits. A settle window takes no real time, in the same order.
pub fn instant() -> Pace {
    Pace::with(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("a paused runtime")
    })
}

impl Ui {
    pub fn new() -> Self {
        Self::on(DemoPhone::new(), false)
    }

    pub fn on(phone: DemoPhone, dark: bool) -> Self {
        Self::scaled(phone, dark, 1.0)
    }

    pub fn scaled(phone: DemoPhone, dark: bool, scale: f32) -> Self {
        Self::paced(phone, dark, scale, instant())
    }

    /// The Demo app with the Demo's settle window (two reads over 6 s) on an engine clock at
    /// `pace`: [`instant`] runs the window with no real waits, in the same order.
    pub fn paced(phone: DemoPhone, dark: bool, scale: f32, pace: Pace) -> Self {
        Self::sized(phone, dark, scale, pace, WINDOW)
    }

    /// [`Ui::paced`] in a window of `size` points.
    pub fn sized(phone: DemoPhone, dark: bool, scale: f32, pace: Pace, size: (f32, f32)) -> Self {
        // Bundled fonts only, so text measures the same on every host. A run that wants the
        // system font for its pictures sets TIDY_SYSTEM_FONTS.
        rune::text::set_system_fonts(std::env::var_os("TIDY_SYSTEM_FONTS").is_some());
        let phone = Arc::new(phone);
        let mut rt = rune::App::new(spec()).headless_runtime(size, Env::new(dark, scale));
        let store = MemStore::default();
        rt.state = Tidy::with_store(
            Backend::Demo(phone.clone()),
            store.clone(),
            &demo_config(),
            pace,
        );
        rt.frame(0.0);
        Self {
            rt,
            phone,
            store,
            size,
        }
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

    /// Whether the element `key` shows whole: inside the window, no clip of a scroll or of
    /// the sheet cuts it, and it is drawn opaque.
    pub fn fully_visible(&self, key: &str) -> bool {
        self.element(key).is_some_and(|e| {
            let [x, y, w, h] = e.rect;
            let [vx, vy, vw, vh] = e.visible;
            w > 0.0
                && h > 0.0
                && x >= 0.0
                && y >= 0.0
                && x + w <= self.size.0
                && y + h <= self.size.1
                && (vx - x).abs() < 0.5
                && (vy - y).abs() < 0.5
                && (vw - w).abs() < 0.5
                && (vh - h).abs() < 0.5
                && e.opacity > 0.99
        })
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

    /// A person's click. A person clicks a send button (Apply, Restore) once they have seen
    /// it: the click waits until the sheet has shown it ([`Tidy::send_armed`]). Tests of a
    /// press that comes too early press without this.
    pub fn click(&mut self, key: &str) {
        if matches!(key, "apply" | "restore") {
            self.until_armed();
        }
        let [x, y] = self.center(key);
        self.rt.pointer_down(x, y);
        self.rt.frame(0.0);
        self.rt.pointer_up(x, y);
        self.frames(3);
    }

    /// Frames until Apply or Restore takes a press, or two seconds of frames.
    pub fn until_armed(&mut self) {
        for _ in 0..120 {
            if self.rt.state.send_armed() {
                return;
            }
            self.rt.frame(1.0 / 60.0);
        }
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

/// The phone's Home Screen grid becomes `cols` columns wide; every icon list stays as it is.
pub fn set_columns(dev: &mut tidy_sim::SimDevice, cols: u8) {
    let g = dev.state().grid;
    dev.state_mut().grid =
        tidy_sim::model::Grid::new(cols, g.rows(), g.dock(), g.folder_cols(), g.folder_rows())
            .expect("a valid grid");
}

/// An apply whose write leaves page 1 in an order nobody asked for: the sheet ends on
/// `NeedsAttention` with a Restore offer.
pub fn needs_attention() -> Ui {
    needs_attention_on(false, 1.0)
}

/// [`needs_attention`] in light or dark, at `scale`.
pub fn needs_attention_on(dark: bool, scale: f32) -> Ui {
    let mut ui = Ui::scaled(DemoPhone::new(), dark, scale);
    ui.edit(tidy_app::scenes::edited);
    ui.phone.interfere_after_send(reverse_first_page);
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| {
        matches!(s.sheet(), tidy_app::sheet::Sheet::Done(_))
    });
    assert_eq!(verdict(&ui), Some(tidy_app::sheet::Verdict::NeedsAttention));
    assert!(ui.has("restore") && ui.has("keep-current"));
    ui
}

/// A Demo phone that keeps a write exactly as sent, so a check by exact content can prove it.
pub fn exact_phone() -> DemoPhone {
    DemoPhone::with_state(tidy_app::demo::seed(), tidy_sim::Quirks::ideal())
}

/// An apply whose write lands, and then the phone stops answering: the sheet ends on
/// `Unconfirmed`, and the journal of the write stays open.
pub fn unconfirmed(phone: DemoPhone) -> Ui {
    unconfirmed_on(phone, false, 1.0)
}

/// [`unconfirmed`] in light or dark, at `scale`.
pub fn unconfirmed_on(phone: DemoPhone, dark: bool, scale: f32) -> Ui {
    let mut ui = Ui::scaled(phone, dark, scale);
    ui.edit(tidy_app::scenes::edited);
    ui.phone.go_silent_after_send();
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |s| {
        matches!(s.sheet(), tidy_app::sheet::Sheet::Done(_))
    });
    assert_eq!(verdict(&ui), Some(tidy_app::sheet::Verdict::Unconfirmed));
    assert_eq!(ui.phone.sends(), 1);
    ui
}

/// The ended sheet's title and detail, in lower case.
pub fn headline(ui: &Ui) -> String {
    match ui.rt.state.sheet() {
        tidy_app::sheet::Sheet::Done(f) => format!("{} {}", f.title, f.detail).to_lowercase(),
        _ => String::new(),
    }
}

/// The first icon of the dock in the draft.
pub fn first_dock_icon(tidy: &Tidy) -> tidy_core::ItemId {
    tidy.draft()
        .dock()
        .iter()
        .find_map(|t| match t {
            tidy_core::DockTile::Icon(i) => Some(i.id().clone()),
            tidy_core::DockTile::Folder(_) => None,
        })
        .expect("an icon in the dock")
}

/// The page of the draft that holds `item`, from 0.
pub fn page_of(tidy: &Tidy, item: &tidy_core::ItemId) -> Option<usize> {
    tidy.draft()
        .pages()
        .iter()
        .position(|p| p.tiles().iter().any(|t| &t.id() == item))
}

/// Reverse the order of icons on pages 1 and 3, one move at a time, until the draft holds `n`
/// changes.
pub fn long_draft(ui: &mut Ui, n: usize) {
    ui.edit(|t| {
        for page in [0, 2] {
            let icons: Vec<tidy_core::ItemId> = t.draft().pages()[page]
                .tiles()
                .iter()
                .filter_map(|x| match x {
                    tidy_core::Tile::Icon(i) => Some(i.id().clone()),
                    _ => None,
                })
                .collect();
            let key = t.draft().pages()[page].key();
            for item in icons {
                if t.lines().len() >= n {
                    return;
                }
                t.edit(|s| {
                    let _ = s.move_item(
                        &item,
                        tidy_core::Place {
                            container: tidy_core::Container::Page(key),
                            index: 0,
                        },
                    );
                });
            }
        }
    });
    assert!(
        ui.rt.state.lines().len() >= n,
        "{}",
        ui.rt.state.lines().len()
    );
}

/// Return, as a person presses it for a sheet's default button. No frame runs.
pub fn press_return(ui: &mut Ui) {
    ui.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
}

/// A web clip nobody approved appears at the end of page 3, as iOS may add one (P25).
pub fn add_web_clip_on_page_3(dev: &mut tidy_sim::SimDevice) {
    let (icon, _) = tidy_sim::fixture::web_clip(
        "00C0FFEE0000BEEF",
        "Stray Clip",
        "https://stray.tidy.invalid/clip",
    );
    let page = &mut dev.state_mut().pages[2];
    let cell = page.slots.iter().map(|s| s.cell + 1).max().unwrap_or(0);
    page.slots.push(tidy_sim::model::Slot { cell, icon });
}

/// Move the first icon of the draft's dock to the front of page 3, as one edit. `None` when
/// there is no such icon or page, or the move fails.
pub fn dock_icon_to_page_3(tidy: &mut Tidy) -> Option<tidy_core::ItemId> {
    let item = tidy.draft().dock().iter().find_map(|t| match t {
        tidy_core::DockTile::Icon(i) => Some(i.id().clone()),
        tidy_core::DockTile::Folder(_) => None,
    })?;
    let target = tidy.draft().pages().get(2)?.key();
    let mut moved = false;
    tidy.edit(|s| {
        moved = s
            .move_item(
                &item,
                tidy_core::Place {
                    container: tidy_core::Container::Page(target),
                    index: 0,
                },
            )
            .is_ok();
    });
    moved.then_some(item)
}

/// Presses on the element `key` with the pointer, with no frame after the release.
pub fn press(ui: &mut Ui, key: &str) {
    let [x, y] = ui.center(key);
    ui.rt.pointer_down(x, y);
    ui.rt.frame(0.0);
    ui.rt.pointer_up(x, y);
}

/// Whether the draft's dock holds `item`.
pub fn in_dock(tidy: &Tidy, item: &tidy_core::ItemId) -> bool {
    tidy.draft().dock().iter().any(|t| &t.id() == item)
}
