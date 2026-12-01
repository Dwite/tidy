//! Synthetic phones: the Demo seed and a seeded generator. Every id, name and URL is made up.
//!
//! Bundle ids are `app.tidy.demo.*`, `app.tidy.system.*` and `app.tidy.synth.*`. The UDID is the fake
//! `00000000-0000000000000000`. Nothing here comes from a real phone (P40).

use std::collections::BTreeMap;

use plist::{Date, Dictionary, Value};

use crate::device::SimDevice;
use crate::model::{App, Footprint, Icon, IconKind, Page, SbState, Slot, Widget};
use crate::place::place;
use crate::quirks::Quirks;
use crate::session::{NoFaults, SimSession};

/// A small deterministic generator (`SplitMix64`). No `rand` dependency, so a seed reproduces everywhere.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A value in `0..n`. `n` must be above zero.
    pub fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next_u64() % u64::try_from(n).unwrap_or(1)).unwrap_or(0)
    }

    pub fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }
}

/// An icon date with fractional seconds, like the ones a read carries. The fraction is a multiple of 1/8 s,
/// so the value is exact as an f64 (the binary wire), in nanoseconds (macOS `SystemTime`) and in 100 ns
/// ticks (Windows `SystemTime`). A read, a client's XML write of it and the next read then agree on every
/// platform.
pub fn frac_date(n: u64) -> Value {
    let eighths = 1 + (n * 3) % 7;
    let text = format!(
        "2026-09-01T10:{:02}:{:02}.{:03}Z",
        (n / 60) % 60,
        n % 60,
        eighths * 125
    );
    Value::Date(Date::from_xml_format(&text).expect("a valid RFC 3339 date"))
}

fn dict(pairs: &[(&str, Value)]) -> Dictionary {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.insert((*k).to_owned(), v.clone());
    }
    d
}

/// An app icon as a read shows it.
pub fn app_icon(bundle: &str, name: &str, n: u64) -> Icon {
    let raw = dict(&[
        ("bundleIdentifier", bundle.into()),
        ("displayIdentifier", bundle.into()),
        ("displayName", name.into()),
        ("bundleVersion", "1.0".into()),
        ("iconModDate", frac_date(n)),
    ]);
    Icon {
        id: bundle.to_owned(),
        kind: IconKind::App,
        raw,
    }
}

/// The icon of an offloaded app: `displayIdentifier` and name only.
pub fn offloaded_icon(bundle: &str, name: &str) -> Icon {
    let raw = dict(&[
        ("displayIdentifier", bundle.into()),
        ("displayName", name.into()),
    ]);
    Icon {
        id: bundle.to_owned(),
        kind: IconKind::Offloaded,
        raw,
    }
}

/// A web clip. `id` is the hex-like display id.
pub fn web_clip(id: &str, name: &str, url: &str) -> (Icon, Dictionary) {
    let raw = dict(&[
        ("displayIdentifier", id.into()),
        ("displayName", name.into()),
        ("webClipURL", url.into()),
        ("iconModDate", frac_date(7)),
        ("iconData", Value::Data(vec![0x89, b'S', b'I', b'M'])),
    ]);
    (
        Icon {
            id: id.to_owned(),
            kind: IconKind::WebClip,
            raw: raw.clone(),
        },
        raw,
    )
}

/// A Safari-style web app: the bundle id differs from the display id.
pub fn web_app(uuid: &str, name: &str, owner: &str) -> (Icon, Dictionary) {
    let raw = dict(&[
        ("bundleIdentifier", owner.into()),
        ("displayIdentifier", uuid.into()),
        ("displayName", name.into()),
        ("iconType", "app".into()),
    ]);
    (
        Icon {
            id: uuid.to_owned(),
            kind: IconKind::WebApp,
            raw: raw.clone(),
        },
        raw,
    )
}

fn footprint_name(size: &str) -> Footprint {
    Footprint::from_grid_size(Some(size))
}

/// A single configured widget. A read exports `uid` as `userSelectedElementIdentifier`.
pub fn widget_single(
    uuid: &str,
    extension: &str,
    container: &str,
    size: &str,
    config_id: &str,
) -> Icon {
    let raw = dict(&[
        ("elementType", "widget".into()),
        ("iconType", "custom".into()),
        ("bundleIdentifier", extension.into()),
        ("containerBundleIdentifier", container.into()),
        ("widgetIdentifier", "main".into()),
        ("displayIdentifier", uuid.into()),
        ("gridSize", size.into()),
    ]);
    let widget = Widget {
        footprint: footprint_name(size),
        stack: false,
        uid: Some(config_id.to_owned()),
        chosen: None,
    };
    Icon {
        id: uuid.to_owned(),
        kind: IconKind::Widget(widget),
        raw,
    }
}

/// A widget stack with the given element ids. The first one is on show.
pub fn widget_stack(uuid: &str, size: &str, elements: &[&str]) -> Icon {
    let elems: Vec<Value> = elements
        .iter()
        .map(|e| {
            Value::Dictionary(dict(&[
                ("uniqueIdentifier", (*e).into()),
                ("bundleIdentifier", "app.tidy.demo.widgets.extension".into()),
                ("containerBundleIdentifier", "app.tidy.demo.widgets".into()),
                ("widgetIdentifier", "stack-member".into()),
            ]))
        })
        .collect();
    let raw = dict(&[
        ("iconType", "custom".into()),
        ("displayIdentifier", uuid.into()),
        ("gridSize", size.into()),
        ("elements", Value::Array(elems)),
    ]);
    let widget = Widget {
        footprint: footprint_name(size),
        stack: true,
        uid: None,
        chosen: elements.first().map(|e| (*e).to_owned()),
    };
    Icon {
        id: uuid.to_owned(),
        kind: IconKind::Widget(widget),
        raw,
    }
}

/// The Siri Suggestions item: `elementType` set, no `iconType` (P37).
pub fn app_predictions(uuid: &str) -> Icon {
    let raw = dict(&[
        ("elementType", "appPredictions".into()),
        ("displayIdentifier", uuid.into()),
        ("gridSize", "medium".into()),
    ]);
    let widget = Widget {
        footprint: footprint_name("medium"),
        stack: false,
        uid: None,
        chosen: None,
    };
    Icon {
        id: uuid.to_owned(),
        kind: IconKind::Widget(widget),
        raw,
    }
}

/// A folder with the given pages.
pub fn folder(name: &str, pages: Vec<Vec<Icon>>) -> Icon {
    let members: Vec<&str> = pages.iter().flatten().map(|c| c.id.as_str()).collect();
    let id = format!("folder:{name}:{}", members.join(","));
    Icon {
        id,
        kind: IconKind::Folder(pages),
        raw: dict(&[("displayName", name.into())]),
    }
}

/// Build a page from icons, packed from cell 0.
pub fn packed_page(state: &mut SbState, icons: Vec<Icon>) -> Page {
    let items: Vec<_> = icons.iter().map(|i| (i.footprint(), None)).collect();
    let fit = place(state.grid, &items);
    let mut pool: Vec<Option<Icon>> = icons.into_iter().map(Some).collect();
    let slots = fit
        .placed
        .iter()
        .filter_map(|&(cell, i)| pool[i].take().map(|icon| Slot { cell, icon }))
        .collect();
    Page {
        id: state.fresh_uuid(),
        slots,
        pins: BTreeMap::new(),
        hidden: false,
    }
}

/// A page of 1x1 icons at explicit cells. Icons after the first gap are pinned, like a page where the user
/// left empty spots.
pub fn gapped_page(state: &mut SbState, icons: Vec<Icon>, cells: &[u8]) -> Page {
    assert_eq!(icons.len(), cells.len(), "one cell per icon");
    let mut pins = BTreeMap::new();
    let mut expected = 0u8;
    for (icon, cell) in icons.iter().zip(cells) {
        if *cell != expected {
            pins.insert(icon.id.clone(), *cell);
        }
        expected = cell + 1;
    }
    let slots = icons
        .into_iter()
        .zip(cells)
        .map(|(icon, &cell)| Slot { cell, icon })
        .collect();
    Page {
        id: state.fresh_uuid(),
        slots,
        pins,
        hidden: false,
    }
}

fn register(state: &mut SbState, icon: &Icon, raw: Dictionary) -> Icon {
    state.web_items.insert(icon.id.clone(), raw);
    icon.clone()
}

/// The Demo phone: a small, believable layout with the hazards Demo should show (a gap, a stack, a web
/// clip, an offloaded app, hidden helper apps, an App Library). Deterministic.
#[allow(clippy::too_many_lines)] // one seed layout, read top to bottom
pub fn demo() -> SbState {
    let mut s = SbState::empty();
    let user = |s: &mut SbState, id: &str, name: &str| {
        s.install(App::user(&format!("app.tidy.demo.{id}"), name));
    };
    let system = |s: &mut SbState, id: &str, name: &str| {
        s.install(App::system(&format!("app.tidy.system.{id}"), name));
    };
    for (id, name) in [
        ("mail", "Mail"),
        ("music", "Music"),
        ("maps", "Maps"),
        ("photos", "Photos"),
        ("camera", "Camera"),
        ("clock", "Clock"),
        ("calendar", "Calendar"),
        ("files", "Files"),
        ("notes", "Notes"),
        ("tasks", "Tasks"),
        ("chat", "Chat"),
        ("podcasts", "Podcasts"),
        ("books", "Books"),
        ("wallet", "Wallet"),
        ("health", "Health"),
        ("stocks", "Stocks"),
        ("calc", "Calc"),
        ("recipes", "Recipes"),
        ("transit", "Transit"),
        ("bank", "Bank"),
        ("arcade", "Arcade"),
        ("puzzle", "Puzzle"),
        ("racer", "Racer"),
        ("chess", "Chess"),
        ("browser", "Browser"),
        ("weather", "Weather"),
        ("archive", "Archive"),
        ("journal", "Journal"),
    ] {
        user(&mut s, id, name);
    }
    for (id, name) in [
        ("phone", "Phone"),
        ("messages", "Messages"),
        ("settings", "Settings"),
        ("tips", "Tips"),
    ] {
        system(&mut s, id, name);
    }
    s.install(App::user("app.tidy.demo.sketchpad", "Sketchpad").offloaded());
    s.install(App::user("app.tidy.demo.newgame", "New Game").placeholder());
    s.install(App::system("app.tidy.system.diagnostics", "Diagnostics").hidden());
    s.install(App::system("app.tidy.system.helper.aegir", "Aegir Helper").helper());
    s.install(App::system("app.tidy.system.helper.sidecar", "Sidecar Helper").helper());

    let ic = |s: &SbState, id: &str, n: u64| app_icon(id, &s.apps[id].name.clone(), n);
    s.dock = vec![
        ic(&s, "app.tidy.system.phone", 1),
        ic(&s, "app.tidy.system.messages", 2),
        ic(&s, "app.tidy.demo.mail", 3),
        ic(&s, "app.tidy.demo.music", 4),
    ];

    // Page 1: a configured weather widget, apps, a folder.
    let weather = widget_single(
        "6F1C0000-0000-4000-8000-000000000001",
        "app.tidy.demo.weather.widget",
        "app.tidy.demo.weather",
        "small",
        "SIM-WEATHER-CITY-1",
    );
    let work = folder(
        "Work",
        vec![vec![
            ic(&s, "app.tidy.demo.tasks", 20),
            ic(&s, "app.tidy.demo.notes", 21),
            ic(&s, "app.tidy.demo.files", 22),
        ]],
    );
    let p1 = vec![
        weather,
        ic(&s, "app.tidy.demo.maps", 10),
        ic(&s, "app.tidy.demo.photos", 11),
        ic(&s, "app.tidy.demo.camera", 12),
        ic(&s, "app.tidy.demo.clock", 13),
        ic(&s, "app.tidy.demo.calendar", 14),
        work,
        ic(&s, "app.tidy.system.settings", 15),
    ];
    let page = packed_page(&mut s, p1);
    s.pages.push(page);

    // Page 2: a stack, a web clip, a web app, an offloaded app, a games folder.
    let stack = widget_stack(
        "6F1C0000-0000-4000-8000-000000000002",
        "medium",
        &["SIM-STACK-ELEM-A", "SIM-STACK-ELEM-B"],
    );
    let (clip, clip_raw) = web_clip(
        "A1B2C3D4E5F60718",
        "Recipes Site",
        "https://demo.tidy.invalid/recipes",
    );
    let clip = register(&mut s, &clip, clip_raw);
    let (wapp, wapp_raw) = web_app(
        "6F1C0000-0000-4000-8000-0000000000A1",
        "Reader",
        "app.tidy.demo.browser",
    );
    let wapp = register(&mut s, &wapp, wapp_raw);
    let games = folder(
        "Games",
        vec![
            vec![
                ic(&s, "app.tidy.demo.arcade", 30),
                ic(&s, "app.tidy.demo.puzzle", 31),
            ],
            vec![ic(&s, "app.tidy.demo.racer", 32)],
        ],
    );
    let p2 = vec![
        stack,
        clip,
        wapp,
        offloaded_icon("app.tidy.demo.sketchpad", "Sketchpad"),
        games,
        ic(&s, "app.tidy.demo.chat", 16),
    ];
    let page = packed_page(&mut s, p2);
    s.pages.push(page);

    // Page 3: a gap at cell 3 (the user left it empty). A read cannot show it.
    let p3 = vec![
        ic(&s, "app.tidy.demo.podcasts", 40),
        ic(&s, "app.tidy.demo.books", 41),
        ic(&s, "app.tidy.demo.wallet", 42),
        ic(&s, "app.tidy.demo.health", 43),
        ic(&s, "app.tidy.demo.stocks", 44),
        ic(&s, "app.tidy.demo.calc", 45),
    ];
    let page = gapped_page(&mut s, p3, &[0, 1, 2, 4, 5, 6]);
    s.pages.push(page);
    s
}

/// The Demo phone with its profile: `ios27_2`, deterministic, and no faults (G15).
pub fn demo_device() -> SimDevice {
    let quirks = Quirks::ios27_2();
    let mut state = demo();
    add_app_predictions_if(&mut state, &quirks);
    SimDevice::new(state, quirks)
}

/// A session over the Demo device. Its type has no faults, with or without the `faults` feature (G15):
///
/// ```compile_fail
/// let mut s = tidy_sim::fixture::demo_session();
/// s.faults_mut().fail_reads = 1;
/// ```
pub fn demo_session() -> SimSession<NoFaults> {
    SimSession::clean(demo_device())
}

/// Put a Siri Suggestions item on page 1 when the profile has one (P37).
pub fn add_app_predictions_if(state: &mut SbState, quirks: &Quirks) {
    if !quirks.app_predictions_item {
        return;
    }
    let grid = state.grid;
    let Some(first) = state.pages.first_mut() else {
        return;
    };
    let mut icons: Vec<Icon> = first.slots.iter().map(|s| s.icon.clone()).collect();
    let mut item = app_predictions("6F1C0000-0000-4000-8000-0000000000B1");
    if quirks.widgets_carry_empty_iconlists {
        item.raw
            .insert("iconLists".into(), Value::Array(Vec::new()));
    }
    icons.insert(0, item);
    let items: Vec<_> = icons.iter().map(|i| (i.footprint(), None)).collect();
    let fit = place(grid, &items);
    if !fit.overflow.is_empty() {
        return;
    }
    let slots: Vec<Slot> = fit
        .placed
        .iter()
        .map(|&(cell, i)| Slot {
            cell,
            icon: icons[i].clone(),
        })
        .collect();
    first.slots = slots;
    first.pins.clear();
}

/// A seeded phone with `pages` pages, `folders` folders and `widgets` widgets. Same seed, same phone.
/// Values are decorated with unknown keys, `Data`, integer and real numbers and fractional dates, so a
/// decoder meets every value type.
pub fn synth(seed: u64, pages: usize, folders: usize, widgets: usize) -> SbState {
    let mut rng = Rng::new(seed);
    let mut s = SbState::empty();
    let wanted = pages * 14 + folders * 5 + 14;
    for i in 0..wanted {
        if i % 6 == 5 {
            s.install(App::system(
                &format!("app.tidy.synth.sys{i:03}"),
                &format!("Synth System {i}"),
            ));
        } else {
            s.install(App::user(
                &format!("app.tidy.synth.a{i:03}"),
                &format!("Synth App {i}"),
            ));
        }
    }
    s.install(App::system("app.tidy.synth.hidden", "Synth Hidden").hidden());
    s.install(App::system("app.tidy.synth.helper", "Synth Helper").helper());
    s.install(App::user("app.tidy.synth.placeholder", "Synth Download").placeholder());
    s.install(App::user("app.tidy.synth.offloaded", "Synth Offloaded").offloaded());

    let mut pool: Vec<String> = s
        .apps
        .values()
        .filter(|a| a.is_re_addable() && !a.is_placeholder_like())
        .map(|a| a.bundle.clone())
        .collect();
    let mut n = 0u64;
    let mut next_app = |s: &SbState, rng: &mut Rng| -> Option<Icon> {
        if pool.is_empty() {
            return None;
        }
        let id = pool.remove(0);
        n += 1;
        let mut icon = app_icon(&id, &s.apps[&id].name.clone(), n);
        decorate(&mut icon.raw, rng);
        Some(icon)
    };

    s.dock = (0..4).filter_map(|_| next_app(&s, &mut rng)).collect();

    let mut widget_icons: Vec<Icon> = (0..widgets).map(|i| synth_widget(i, &mut rng)).collect();
    let mut folder_icons: Vec<Icon> = Vec::new();
    for f in 0..folders {
        let count = 2 + rng.below(6);
        let children: Vec<Icon> = (0..count).filter_map(|_| next_app(&s, &mut rng)).collect();
        if !children.is_empty() {
            let mut icon = folder(&format!("Synth Folder {f}"), vec![children]);
            decorate(&mut icon.raw, &mut rng);
            folder_icons.push(icon);
        }
    }
    for p in 0..pages {
        let mut icons: Vec<Icon> = Vec::new();
        if !widget_icons.is_empty() && (p % 2 == 0 || widget_icons.len() > pages - p) {
            icons.push(widget_icons.remove(0));
        }
        if !folder_icons.is_empty() {
            icons.push(folder_icons.remove(0));
        }
        if p == 0 {
            let (clip, raw) = web_clip(
                "00C0FFEE00000001",
                "Synth Clip",
                "https://synth.tidy.invalid/clip",
            );
            icons.push(register(&mut s, &clip, raw));
            icons.push(offloaded_icon(
                "app.tidy.synth.offloaded",
                "Synth Offloaded",
            ));
        }
        let budget = 10 + rng.below(8);
        let used: usize = icons
            .iter()
            .map(|i| usize::from(i.footprint().w) * usize::from(i.footprint().h))
            .sum();
        for _ in 0..budget.saturating_sub(used) {
            match next_app(&s, &mut rng) {
                Some(icon) => icons.push(icon),
                None => break,
            }
        }
        let page =
            if p == 1 && icons.iter().all(|i| i.footprint() == Footprint::ONE) && icons.len() > 4 {
                let cells: Vec<u8> = (0..icons.len())
                    .map(|i| u8::try_from(i + usize::from(i >= 2)).unwrap_or(0))
                    .collect();
                gapped_page(&mut s, icons, &cells)
            } else {
                packed_page(&mut s, icons)
            };
        if !page.slots.is_empty() {
            s.pages.push(page);
        }
    }
    s
}

fn synth_widget(i: usize, rng: &mut Rng) -> Icon {
    let uuid = format!("5E7C0000-0000-4000-8000-{:012X}", 0x100 + i);
    let size = if rng.chance(3) { "medium" } else { "small" };
    let mut icon = if i.is_multiple_of(2) {
        widget_single(
            &uuid,
            "app.tidy.synth.widgets.extension",
            "app.tidy.synth.widgets",
            size,
            &format!("SIM-SYNTH-W{i}"),
        )
    } else {
        widget_stack(
            &uuid,
            size,
            &[&format!("SIM-SYNTH-S{i}A"), &format!("SIM-SYNTH-S{i}B")],
        )
    };
    decorate(&mut icon.raw, rng);
    icon
}

/// Add the odd values a real read carries: an unknown key of a random value type, and an empty
/// `iconLists` on some widgets.
fn decorate(raw: &mut Dictionary, rng: &mut Rng) {
    match rng.below(7) {
        0 => {
            raw.insert("x-tidy-blob".into(), Value::Data(vec![0, 1, 2, 0xFE]));
        }
        1 => {
            raw.insert("x-tidy-weight".into(), Value::Integer(3.into()));
        }
        2 => {
            raw.insert("x-tidy-weight".into(), Value::Real(3.0));
        }
        3 => {
            raw.insert("x-tidy-flag".into(), Value::Boolean(true));
        }
        4 => {
            raw.insert("x-tidy-seen".into(), frac_date(rng.next_u64() % 3600));
        }
        _ => {}
    }
}
