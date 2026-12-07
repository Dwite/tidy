//! The Home Screen the Demo phone opens on: four pages, two folders, a widget, a stack, a web
//! clip, an offloaded app and the hidden helpers a phone always has. App names are invented.
//!
//! The same screen the app's Demo opens on (`tidy-app`, `demo/seed.rs`): both are built from
//! `tidy_sim::fixture` parts. `tidy_sim::fixture::demo` is not used because validation refuses a
//! write over it (a widget shares a page with icons), and a Demo that cannot write shows nothing.
//! The two copies should move into `tidy-sim` together.

use tidy_sim::fixture::{
    app_icon, folder, offloaded_icon, packed_page, web_app, web_clip, widget_single, widget_stack,
};
use tidy_sim::{App, Icon, SbState};

/// `app.tidy.demo.<slug>` for a display name.
fn bundle(name: &str) -> String {
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!("app.tidy.demo.{slug}")
}

struct Seed {
    state: SbState,
    tick: u64,
}

impl Seed {
    /// Install an app and give back its icon.
    fn app(&mut self, name: &str) -> Icon {
        let id = bundle(name);
        self.state.install(App::user(&id, name));
        self.tick += 1;
        app_icon(&id, name, self.tick)
    }

    fn apps(&mut self, names: &[&str]) -> Vec<Icon> {
        names.iter().map(|n| self.app(n)).collect()
    }
}

/// The Demo phone's state. Deterministic: two calls give equal states.
#[must_use]
pub fn seed() -> SbState {
    let mut s = Seed {
        state: SbState::empty(),
        tick: 0,
    };

    let dock = s.apps(&["Calls", "Chat", "Mailroom", "Tunes"]);
    s.state.dock = dock;

    let work_apps = s.apps(&["Tasks Board", "Docs Draft", "Slides Studio", "Sheets Grid"]);
    let work = folder("Work", vec![work_apps]);
    let mut page1 = s.apps(&[
        "Notes 2",
        "Calendar Pro",
        "Clock Tower",
        "Maps Atlas",
        "Photo Roll",
        "Camera Kit",
        "Files Hub",
        "Wallet Lite",
    ]);
    page1.push(work);
    page1.extend(s.apps(&[
        "Voice Memo",
        "Compass Rose",
        "Translate Now",
        "Settings Panel",
        "Fitness Loop",
        "Health Pulse",
        "Sleep Moon",
        "Podcast Plus",
    ]));
    let page = packed_page(&mut s.state, page1);
    s.state.pages.push(page);

    // A widget shares its page with no other item: validation refuses a write that mixes them.
    s.state
        .install(App::user(&bundle("Weather Lab"), "Weather Lab"));
    let weather = widget_single(
        "6F1C0000-0000-4000-8000-000000000001",
        &format!("{}.widget", bundle("Weather Lab")),
        &bundle("Weather Lab"),
        "large",
        "DEMO-WEATHER-CITY-1",
    );
    let page = packed_page(&mut s.state, vec![weather]);
    s.state.pages.push(page);

    let (clip, clip_raw) = web_clip(
        "A1B2C3D4E5F60718",
        "Recipe Site",
        "https://demo.tidy.invalid/recipes",
    );
    s.state.web_items.insert(clip.id.clone(), clip_raw);
    let (reader, reader_raw) = web_app(
        "6F1C0000-0000-4000-8000-0000000000A1",
        "Reader",
        &bundle("Browser Lite"),
    );
    s.state
        .install(App::user(&bundle("Browser Lite"), "Browser Lite"));
    s.state.web_items.insert(reader.id.clone(), reader_raw);
    let games_apps = s.apps(&["Puzzle Park", "Chess Club", "Racer X", "Pixel Farm"]);
    let games = folder("Games", vec![games_apps]);
    s.state
        .install(App::user(&bundle("Sketchbook"), "Sketchbook").offloaded());
    let mut page3 = s.apps(&[
        "Audio Shelf",
        "Radio Wave",
        "Recipe Box",
        "Travel Pass",
        "Transit Map",
        "Flight Deck",
        "Budget Bee",
        "Coin Tracker",
    ]);
    page3.push(clip);
    page3.push(reader);
    page3.push(games);
    page3.extend(s.apps(&[
        "Journal Pen",
        "Habit Garden",
        "Focus Timer",
        "Language Lab",
        "Code Pad",
        "Paint Box",
    ]));
    page3.push(offloaded_icon(&bundle("Sketchbook"), "Sketchbook"));
    let page = packed_page(&mut s.state, page3);
    s.state.pages.push(page);

    let stack = widget_stack(
        "6F1C0000-0000-4000-8000-000000000002",
        "medium",
        &["DEMO-STACK-ELEM-A", "DEMO-STACK-ELEM-B"],
    );
    let page = packed_page(&mut s.state, vec![stack]);
    s.state.pages.push(page);

    s.state
        .install(App::system("app.tidy.system.diagnostics", "Diagnostics").hidden());
    s.state
        .install(App::system("app.tidy.system.helper.aegir", "Aegir Helper").helper());
    s.state
        .install(App::system("app.tidy.system.helper.sidecar", "Sidecar Helper").helper());
    s.state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seed_is_deterministic_and_synthetic() {
        let (a, b) = (seed(), seed());
        assert_eq!(a, b);
        assert_eq!(a.udid, tidy_sim::FAKE_UDID);
        assert!(
            a.apps.keys().all(|id| id.starts_with("app.tidy.")),
            "every bundle id is made up"
        );
        assert_eq!(a.pages.len(), 4);
        assert_eq!(a.dock.len(), 4);
    }
}
