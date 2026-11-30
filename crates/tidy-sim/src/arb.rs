//! proptest strategies shared by core and engine tests (O§13).
//!
//! Generation is seed driven: the strategies draw a seed and a few sizes and call `fixture::synth`, so a
//! failing case reproduces from its printed seed. Only the sizes shrink.

use plist::Value;
use proptest::prelude::*;

use crate::device::SimDevice;
use crate::fixture::{add_app_predictions_if, synth};
use crate::model::{App, AppKind};
use crate::quirks::Quirks;

/// A phone with a random layout under the given profile: unknown keys, fractional dates, `Data`, integer
/// and real values, widget `iconLists`, and an `appPredictions` item when the profile has one.
pub fn arb_device(quirks: Quirks) -> impl Strategy<Value = SimDevice> {
    (any::<u64>(), 0..=6usize, 0..=3usize, 0..=3usize).prop_map(
        move |(seed, pages, folders, widgets)| {
            let mut state = synth(seed, pages, folders, widgets);
            add_app_predictions_if(&mut state, &quirks);
            SimDevice::new(state, quirks.clone())
        },
    )
}

/// A raw `getIconState` reply as a plist value: the list `[dock, page, ...]`. Use `arb_device` when the
/// test also needs the matching inventory.
pub fn arb_raw_state(quirks: Quirks) -> impl Strategy<Value = Value> {
    arb_device(quirks).prop_map(|mut dev| {
        let bytes = dev.get_icon_state();
        Value::from_reader(std::io::Cursor::new(bytes)).expect("the sim writes valid plists")
    })
}

/// A random inventory: User, System and other apps, some hidden, offloaded, placeholders or helpers.
/// It is independent of any layout.
pub fn arb_inventory() -> impl Strategy<Value = Vec<App>> {
    prop::collection::vec((0..20u8, any::<bool>(), 0..8u8), 0..40).prop_map(|rows| {
        rows.into_iter()
            .enumerate()
            .map(|(i, (kind, hidden, flag))| {
                let bundle = format!("app.tidy.arb.a{i:03}");
                let name = format!("Arb App {i}");
                let mut app = match kind {
                    0 => App {
                        kind: AppKind::Other("Internal".to_owned()),
                        ..App::user(&bundle, &name)
                    },
                    1..=6 => App::system(&bundle, &name),
                    _ => App::user(&bundle, &name),
                };
                app.hidden = hidden && matches!(app.kind, AppKind::System);
                match flag {
                    0 => app.offloaded = true,
                    1 => app.placeholder = true,
                    2 if app.hidden => app.helper = true,
                    _ => {}
                }
                app
            })
            .collect()
    })
}
