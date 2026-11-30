//! `pNN_sim_catches_*`: a deliberately wrong payload goes to the sim, and the next read (or the oracle
//! view of the state) shows the damage the spec documents (O§13). Each test names the spec row it encodes.
//! The real fixes live in later PRs; these tests prove the oracle bites.
#![allow(clippy::too_many_lines, clippy::similar_names)]

mod common;

use common::{
    all_ids, app_ids, app_item, find, has_note, ignored_for, ignored_mut, is_folder, item_id,
    map_items, page_ids, page_mut, payload_as_read, payload_from, read, send, text, values, xml,
};
use plist::{Dictionary, Value};
use tidy_sim::fixture::{self, demo, web_clip};
use tidy_sim::{LookupOptions, Quirks, SetNote, SimDevice, WebReturn};

const WEATHER: &str = "6F1C0000-0000-4000-8000-000000000001";
const STACK: &str = "6F1C0000-0000-4000-8000-000000000002";
const CLIP: &str = "A1B2C3D4E5F60718";
const WEB_APP: &str = "6F1C0000-0000-4000-8000-0000000000A1";
const HELPER: &str = "app.tidy.system.helper.aegir";

fn dev(q: Quirks) -> SimDevice {
    SimDevice::new(demo(), q)
}

/// The three real iOS profiles. The hazards fire on all of them unless a test says otherwise.
fn real() -> [(&'static str, Quirks); 3] {
    [
        ("ios26_6", Quirks::ios26_6()),
        ("ios27_0", Quirks::ios27_0()),
        ("ios27_2", Quirks::ios27_2()),
    ]
}

fn correct(d: &mut SimDevice) -> Dictionary {
    let lists = read(d);
    let ignored = ignored_for(d, &lists, &LookupOptions::for_write());
    payload_from(&lists, ignored)
}

// ---- P1: list-form write (W1) ---------------------------------------------------------------

#[test]
fn p01_sim_catches_list_form_write() {
    for (name, q) in real() {
        let mut d = dev(q);
        let before = read(&mut d);
        let library: Vec<String> = d
            .state()
            .library()
            .into_iter()
            .filter(|id| d.state().apps.contains_key(id))
            .collect();
        assert!(library.len() >= 5, "{name}: the demo has an App Library");

        // The list form `[dock, page, ...]`, exactly as read. No `ignored` exists in it.
        let list = Value::Array(before.iter().map(|l| values(l)).collect());
        let r = d.set_icon_state(&xml(&common::request(list)));

        assert!(
            has_note(&r, |n| matches!(n, SetNote::ListFormReadded(_))),
            "{name}"
        );
        let after_ids = all_ids(&read(&mut d));
        for id in &library {
            assert!(
                after_ids.contains(id),
                "{name}: App Library app {id} came back to a page"
            );
        }
        // Hidden apps and helpers are never shown.
        assert!(!after_ids.contains(HELPER), "{name}");
        assert!(!after_ids.contains("app.tidy.system.diagnostics"), "{name}");
    }
}

#[test]
fn p01_ideal_phone_leaves_a_list_form_write_alone() {
    let mut d = dev(Quirks::ideal());
    let before = read(&mut d);
    let list = Value::Array(before.iter().map(|l| values(l)).collect());
    d.set_icon_state(&xml(&common::request(list)));
    assert_eq!(all_ids(&read(&mut d)), all_ids(&before));
}

// ---- P2: `ignored` short or missing (W2, W3, W12) -------------------------------------------

#[test]
fn p02_sim_catches_ignored_with_user_apps_only() {
    for (name, q) in real() {
        let mut d = dev(q);
        let lists = read(&mut d);
        let user_only: Vec<String> = common::inventory(&d, &LookupOptions::for_write())
            .into_iter()
            .filter(|a| a.kind == "User" && !app_ids(&lists).contains(&a.id))
            .map(|a| a.id)
            .collect();
        let r = send(&mut d, &payload_from(&lists, user_only));
        assert!(
            has_note(
                &r,
                |n| matches!(n, SetNote::UnaccountedReadded(ids) if ids.contains(&"app.tidy.system.tips".to_owned()))
            ),
            "{name}"
        );
        let after = all_ids(&read(&mut d));
        assert!(
            after.contains("app.tidy.system.tips"),
            "{name}: the stock app came back"
        );
        assert!(
            !after.contains("app.tidy.demo.archive"),
            "{name}: listed User apps stayed in the Library"
        );
    }
}

#[test]
fn p02_sim_catches_missing_ignored_key() {
    for (name, q) in real() {
        let mut d = dev(q);
        let mut p = correct(&mut d);
        p.remove("ignored");
        let library: Vec<String> = d
            .state()
            .library()
            .into_iter()
            .filter(|id| d.state().apps.contains_key(id))
            .collect();
        send(&mut d, &p);
        let after = all_ids(&read(&mut d));
        for id in &library {
            assert!(after.contains(id), "{name}: {id}");
        }
    }
}

#[test]
fn p02_a_complete_ignored_list_changes_nothing() {
    for (name, q) in Quirks::profiles() {
        let mut d = dev(q);
        let before = all_ids(&read(&mut d));
        let p = correct(&mut d);
        let r = send(&mut d, &p);
        assert!(
            !has_note(&r, |n| matches!(
                n,
                SetNote::UnaccountedReadded(_) | SetNote::ListFormReadded(_)
            )),
            "{name}"
        );
        assert_eq!(all_ids(&read(&mut d)), before, "{name}");
    }
}

// ---- P3: placeholders and offloaded apps (W4) -----------------------------------------------

#[test]
fn p03_sim_catches_lookup_without_show_placeholders() {
    for (name, q) in real() {
        let mut d = dev(q);
        let plain = common::inventory(&d, &LookupOptions::without_placeholders());
        let full = common::inventory(&d, &LookupOptions::for_write());
        assert!(
            !plain.iter().any(|a| a.id == "app.tidy.demo.newgame"),
            "{name}: hidden without the flag"
        );
        assert!(
            !plain.iter().any(|a| a.id == "app.tidy.demo.sketchpad"),
            "{name}"
        );
        let game = full
            .iter()
            .find(|a| a.id == "app.tidy.demo.newgame")
            .unwrap();
        assert!(
            game.placeholder && !game.demoted,
            "{name}: a download is a placeholder, not demoted"
        );
        assert!(
            full.iter()
                .find(|a| a.id == "app.tidy.demo.sketchpad")
                .unwrap()
                .demoted
        );

        // `ignored` built from the placeholder-blind lookup misses the downloading app.
        let lists = read(&mut d);
        let blind = ignored_for(&d, &lists, &LookupOptions::without_placeholders());
        assert!(!blind.contains(&"app.tidy.demo.newgame".to_owned()));
        send(&mut d, &payload_from(&lists, blind));
        let after = read(&mut d);
        let item = find(&after, "app.tidy.demo.newgame")
            .unwrap_or_else(|| panic!("{name}: put on a page"));
        assert!(
            item.contains_key("bundleIdentifier"),
            "{name}: a download uses the two-key form"
        );
    }
}

/// W4 for an offloaded app that sits in the App Library, not on a page: the placeholder-blind lookup
/// leaves it out of `ignored`, and SpringBoard puts its icon on a page.
#[test]
fn p03_sim_catches_an_offloaded_library_app_left_out_of_ignored() {
    const OLD_MAP: &str = "app.tidy.demo.oldmap";
    for (name, q) in real() {
        let mut d = dev(q);
        d.state_mut()
            .install(tidy_sim::App::user(OLD_MAP, "Old Map").offloaded());
        let lists = read(&mut d);
        assert!(!all_ids(&lists).contains(OLD_MAP), "{name}: not on screen");
        assert!(
            d.state().library().contains(OLD_MAP),
            "{name}: in the Library"
        );

        let full = ignored_for(&d, &lists, &LookupOptions::for_write());
        assert!(full.contains(&OLD_MAP.to_owned()), "{name}");
        let blind = ignored_for(&d, &lists, &LookupOptions::without_placeholders());
        assert!(
            !blind.contains(&OLD_MAP.to_owned()),
            "{name}: the blind lookup misses it"
        );

        let r = send(&mut d, &payload_from(&lists, blind));
        assert!(
            has_note(
                &r,
                |n| matches!(n, SetNote::UnaccountedReadded(ids) if ids.contains(&OLD_MAP.to_owned()))
            ),
            "{name}"
        );
        let after = read(&mut d);
        let item = find(&after, OLD_MAP).unwrap_or_else(|| panic!("{name}: put on a page"));
        assert!(
            !item.contains_key("bundleIdentifier"),
            "{name}: an offloaded icon carries `displayIdentifier` only"
        );
        assert!(!d.state().library().contains(OLD_MAP), "{name}");
    }
}

// ---- P4: `ignored` goes stale between read and write (C7) -----------------------------------

#[test]
fn p04_sim_catches_ignored_computed_before_an_install() {
    for (name, q) in real() {
        let mut d = dev(q);
        let p = correct(&mut d);
        // The user installs an app after `ignored` was computed.
        d.state_mut()
            .install(tidy_sim::App::user("app.tidy.demo.latecomer", "Latecomer"));
        let r = send(&mut d, &p);
        assert!(
            has_note(
                &r,
                |n| matches!(n, SetNote::UnaccountedReadded(ids) if ids == &["app.tidy.demo.latecomer".to_owned()])
            ),
            "{name}"
        );
        let after = read(&mut d);
        assert!(
            find(&after, "app.tidy.demo.latecomer").is_some()
                || all_ids(&after).contains("app.tidy.demo.latecomer"),
            "{name}"
        );
    }
    let mut d = dev(Quirks::ideal());
    let p = correct(&mut d);
    d.state_mut()
        .install(tidy_sim::App::user("app.tidy.demo.latecomer", "Latecomer"));
    send(&mut d, &p);
    assert!(
        !all_ids(&read(&mut d)).contains("app.tidy.demo.latecomer"),
        "ideal: it goes to the Library"
    );
}

// ---- P5: `iconType: folder` (W5) ------------------------------------------------------------

fn folder_marker(p: &mut Dictionary) {
    map_items(p, |d| {
        if is_folder(d) {
            d.remove("listType");
            d.insert("iconType".into(), "folder".into());
        }
    });
}

#[test]
fn p05_sim_catches_icontype_folder_marker() {
    for (name, q) in real() {
        let mut d = dev(q);
        let mut p = correct(&mut d);
        folder_marker(&mut p);
        let r = send(&mut d, &p);
        assert!(
            has_note(
                &r,
                |n| matches!(n, SetNote::FolderMarkerDropped { name: Some(n), .. } if n == "Work")
            ),
            "{name}"
        );
        let after = read(&mut d);
        assert!(
            after.iter().flatten().all(|i| !is_folder(i)),
            "{name}: both folders vanished, no error"
        );
        // The children are unaccounted for, so they come back as loose apps.
        let ids = all_ids(&after);
        assert!(
            ids.contains("app.tidy.demo.tasks") && ids.contains("app.tidy.demo.arcade"),
            "{name}"
        );
    }
}

#[test]
fn p05_a_folder_written_as_list_type_survives() {
    for (name, q) in Quirks::profiles() {
        let mut d = dev(q);
        let p = correct(&mut d);
        send(&mut d, &p);
        let after = read(&mut d);
        let names: Vec<String> = after
            .iter()
            .flatten()
            .filter(|i| is_folder(i))
            .filter_map(|i| text(i, "displayName"))
            .collect();
        assert_eq!(names, ["Work", "Games"], "{name}");
    }
}

#[test]
fn p05_ideal_phone_upgrades_the_marker() {
    let mut d = dev(Quirks::ideal());
    let mut p = correct(&mut d);
    folder_marker(&mut p);
    send(&mut d, &p);
    let after = read(&mut d);
    assert_eq!(after.iter().flatten().filter(|i| is_folder(i)).count(), 2);
}

// ---- P10: web clips and web apps cannot be left out (W8, C2) --------------------------------

fn without_web_items(p: &mut Dictionary) {
    for n in 0..3 {
        page_mut(p, n).retain(|v| {
            let id = item_id(v.as_dictionary().unwrap());
            id != CLIP && id != WEB_APP
        });
    }
}

#[test]
fn p10_sim_catches_missing_web_clip() {
    for (name, q) in real() {
        let how = q.web_item_returns;
        let mut d = dev(q);
        let mut p = correct(&mut d);
        without_web_items(&mut p);
        let r = send(&mut d, &p);
        assert!(
            has_note(
                &r,
                |n| matches!(n, SetNote::WebItemReturned { id, .. } if id == CLIP)
            ),
            "{name}"
        );
        let after = read(&mut d);
        match how {
            WebReturn::NewLastPage => {
                assert_eq!(after.len() - 1, 4, "{name}: a new last page");
                let mut last = page_ids(&after, 3);
                last.sort();
                assert_eq!(last, [WEB_APP, CLIP], "{name}");
            }
            WebReturn::FirstFreeSpot => {
                assert_eq!(after.len() - 1, 3, "{name}: no new page");
                assert!(
                    page_ids(&after, 0).contains(&CLIP.to_owned()),
                    "{name}: the first free spot"
                );
            }
            WebReturn::Gone => unreachable!(),
        }
    }
}

#[test]
fn p10_listing_the_web_items_in_ignored_removes_them() {
    // HM's workaround. A guess on our side (OQ7): the spec does not say what the phone does.
    for (name, q) in real() {
        let mut d = dev(q);
        let mut p = correct(&mut d);
        without_web_items(&mut p);
        ignored_mut(&mut p).extend([Value::from(CLIP), Value::from(WEB_APP)]);
        let r = send(&mut d, &p);
        assert!(
            has_note(
                &r,
                |n| matches!(n, SetNote::WebItemLeftScreen(id) if id == CLIP)
            ),
            "{name}"
        );
        assert!(!all_ids(&read(&mut d)).contains(CLIP), "{name}");
    }
}

// ---- P11: hidden helper app on a page (W9) --------------------------------------------------

#[test]
fn p11_sim_catches_helper_app_on_a_page() {
    for (name, q) in real() {
        let mut d = dev(q);
        let mut p = correct(&mut d);
        ignored_mut(&mut p).retain(|v| v.as_string() != Some(HELPER));
        page_mut(&mut p, 0).push(Value::Dictionary(app_item(HELPER)));
        let r = send(&mut d, &p);
        assert!(
            has_note(
                &r,
                |n| matches!(n, SetNote::HelperDropped(id) if id == HELPER)
            ),
            "{name}"
        );
        assert!(
            !all_ids(&read(&mut d)).contains(HELPER),
            "{name}: SpringBoard dropped it"
        );
    }
    let mut d = dev(Quirks::ideal());
    let mut p = correct(&mut d);
    ignored_mut(&mut p).retain(|v| v.as_string() != Some(HELPER));
    page_mut(&mut p, 0).push(Value::Dictionary(app_item(HELPER)));
    send(&mut d, &p);
    assert!(
        all_ids(&read(&mut d)).contains(HELPER),
        "ideal: nothing is dropped"
    );
}

// ---- P12: single widget without uniqueIdentifier (W10) --------------------------------------

#[test]
fn p12_sim_catches_widget_without_unique_identifier() {
    for (name, q) in real() {
        let mut d = dev(q);
        let lists = read(&mut d);
        let ignored = ignored_for(&d, &lists, &LookupOptions::for_write());
        let before = text(
            find(&lists, WEATHER).unwrap(),
            "userSelectedElementIdentifier",
        )
        .unwrap();
        assert!(
            !find(&lists, WEATHER)
                .unwrap()
                .contains_key("uniqueIdentifier"),
            "{name}: a read never exports it"
        );

        // Items exactly as read: no `uniqueIdentifier`.
        let r = send(&mut d, &payload_as_read(&lists, ignored.clone()));
        assert!(
            has_note(&r, |n| matches!(n, SetNote::WidgetIdReassigned { .. })),
            "{name}"
        );
        let after = text(
            find(&read(&mut d), WEATHER).unwrap(),
            "userSelectedElementIdentifier",
        )
        .unwrap();
        assert_ne!(after, before, "{name}: the settings are orphaned");

        // The fix: copy the selected id into `uniqueIdentifier`.
        let mut d = dev(Quirks::ios27_2());
        let lists = read(&mut d);
        send(&mut d, &payload_from(&lists, ignored));
        let kept = text(
            find(&read(&mut d), WEATHER).unwrap(),
            "userSelectedElementIdentifier",
        )
        .unwrap();
        assert_eq!(kept, before, "{name}");
    }
}

#[test]
fn p12_ideal_phone_keeps_the_widget_id() {
    let mut d = dev(Quirks::ideal());
    let lists = read(&mut d);
    let before = text(
        find(&lists, WEATHER).unwrap(),
        "userSelectedElementIdentifier",
    )
    .unwrap();
    let ignored = ignored_for(&d, &lists, &LookupOptions::for_write());
    send(&mut d, &payload_as_read(&lists, ignored));
    assert_eq!(
        text(
            find(&read(&mut d), WEATHER).unwrap(),
            "userSelectedElementIdentifier"
        )
        .unwrap(),
        before
    );
}

// ---- P13: a stack must not gain `uniqueIdentifier` ------------------------------------------

#[test]
fn p13_sim_catches_stack_gaining_a_unique_identifier() {
    for (name, q) in Quirks::profiles() {
        let mut d = dev(q);
        let mut p = correct(&mut d);
        map_items(&mut p, |i| {
            if item_id(i) == STACK {
                let sel = i.get("userSelectedElementIdentifier").cloned().unwrap();
                i.insert("uniqueIdentifier".into(), sel);
            }
        });
        send(&mut d, &p);
        let after = read(&mut d);
        let stack = find(&after, STACK).unwrap();
        // SpringBoard saves it verbatim, so the stack now differs from what the phone had (spec row [inf]).
        assert!(stack.contains_key("uniqueIdentifier"), "{name}");
    }
}

// ---- P14: the chosen stack element is dropped by a write ------------------------------------

#[test]
fn p14_sim_catches_stack_selection_reset() {
    for (name, q) in Quirks::profiles() {
        let dropped = q.stack_selection_dropped;
        let mut d = dev(q);
        assert_eq!(
            text(
                find(&read(&mut d), STACK).unwrap(),
                "userSelectedElementIdentifier"
            )
            .as_deref(),
            Some("SIM-STACK-ELEM-A")
        );
        let p = correct(&mut d);
        let r = send(&mut d, &p);
        let after = text(
            find(&read(&mut d), STACK).unwrap(),
            "userSelectedElementIdentifier",
        );
        if dropped {
            assert_eq!(after, None, "{name}");
            assert!(
                has_note(&r, |n| matches!(n, SetNote::StackSelectionReset(_))),
                "{name}"
            );
        } else {
            assert_eq!(after.as_deref(), Some("SIM-STACK-ELEM-A"), "{name}");
        }
    }
}

// ---- P15: more than 15 pages (W6) -----------------------------------------------------------

#[test]
fn p15_sim_catches_more_than_fifteen_pages() {
    for (name, q) in Quirks::profiles() {
        let capped = q.max_pages.is_some();
        let mut d = dev(q);
        let mut p = correct(&mut d);
        // One icon per page: 15 pages, then everything else on a 16th.
        let items: Vec<Value> = (0..3).flat_map(|n| page_mut(&mut p, n).clone()).collect();
        let (singles, rest) = items.split_at(15);
        let mut pages: Vec<Value> = singles
            .iter()
            .map(|i| Value::Array(vec![i.clone()]))
            .collect();
        pages.push(Value::Array(rest.to_vec()));
        assert_eq!(pages.len(), 16);
        p.insert("iconLists".into(), Value::Array(pages));
        let r = send(&mut d, &p);
        let after = read(&mut d);
        if capped {
            assert_eq!(after.len() - 1, 15, "{name}: the 16th page is dropped");
            assert!(
                has_note(&r, |n| matches!(n, SetNote::PagesDropped(1))),
                "{name}"
            );
            let dropped: Vec<String> = rest
                .iter()
                .map(|v| item_id(v.as_dictionary().unwrap()))
                .collect();
            let kept = all_ids(&after);
            assert!(
                dropped.iter().all(|id| !kept.contains(id)),
                "{name}: its icons left the screen"
            );
        } else {
            assert_eq!(after.len() - 1, 16, "{name}");
        }
    }
}

// ---- P17: empty pages are not kept ----------------------------------------------------------

#[test]
fn p17_sim_drops_empty_pages() {
    for (name, q) in Quirks::profiles() {
        let mut d = dev(q);
        let mut p = correct(&mut d);
        if let Some(Value::Array(pages)) = p.get_mut("iconLists") {
            pages.insert(1, Value::Array(Vec::new()));
        }
        let r = send(&mut d, &p);
        assert!(
            has_note(&r, |n| matches!(n, SetNote::EmptyPageDropped)),
            "{name}"
        );
        assert_eq!(read(&mut d).len() - 1, 3, "{name}");
    }
}

// ---- P18 / P19: gaps need pins, in screen order ---------------------------------------------

const GAP_PAGE: usize = 2;

fn pin_payload(d: &mut SimDevice, order: &[&str], pin: (&str, i64)) -> Dictionary {
    let mut p = correct(d);
    let by_id: std::collections::BTreeMap<String, Value> = page_mut(&mut p, GAP_PAGE)
        .iter()
        .map(|v| (item_id(v.as_dictionary().unwrap()), v.clone()))
        .collect();
    *page_mut(&mut p, GAP_PAGE) = order.iter().map(|id| by_id[*id].clone()).collect();
    let uuids = [
        "11111111-0000-4000-8000-000000000001",
        "11111111-0000-4000-8000-000000000002",
        "11111111-0000-4000-8000-000000000003",
    ];
    p.insert(
        "listUniqueIdentifiers".into(),
        Value::Array(uuids.iter().map(|u| Value::from(*u)).collect()),
    );
    let mut fixed = Dictionary::new();
    fixed.insert(pin.0.into(), Value::from(pin.1));
    let mut entry = Dictionary::new();
    entry.insert("fixedLocations".into(), Value::Dictionary(fixed));
    entry.insert("fixedLocationsGridColumns".into(), Value::from(4));
    entry.insert("fixedLocationsGridRows".into(), Value::from(6));
    let mut meta = Dictionary::new();
    meta.insert(uuids[GAP_PAGE].into(), Value::Dictionary(entry));
    p.insert("listMetadata".into(), Value::Dictionary(meta));
    p
}

const GAP_ORDER: [&str; 6] = [
    "app.tidy.demo.podcasts",
    "app.tidy.demo.books",
    "app.tidy.demo.wallet",
    "app.tidy.demo.health",
    "app.tidy.demo.stocks",
    "app.tidy.demo.calc",
];

#[test]
fn p18_sim_catches_a_write_without_pins_on_a_gapped_page() {
    for (name, q) in real() {
        let mut d = dev(q);
        assert!(
            d.state().pages[GAP_PAGE].has_gap(4),
            "{name}: the demo page has a gap at cell 3"
        );
        let before = read(&mut d);
        let p = correct(&mut d);
        let r = send(&mut d, &p);
        assert!(
            has_note(&r, |n| matches!(n, SetNote::GapsClosed { .. })),
            "{name}"
        );
        // The read cannot show it; the oracle can.
        assert_eq!(
            d.state().pages[GAP_PAGE].cells(),
            [0, 1, 2, 3, 4, 5],
            "{name}: the gap closed"
        );
        assert_eq!(
            common::without_stack_selection(&read(&mut d)),
            common::without_stack_selection(&before),
            "{name}: a read looks the same either way"
        );
    }
}

#[test]
fn p18_pins_keep_the_gap() {
    for (name, q) in real() {
        let mut d = dev(q);
        let p = pin_payload(&mut d, &GAP_ORDER, ("app.tidy.demo.health", 4));
        // Pages 0 and 1 have no pins; only the gapped page matters here.
        let r = send(&mut d, &p);
        assert!(
            !has_note(&r, |n| matches!(n, SetNote::PinsIgnored)),
            "{name}"
        );
        assert_eq!(
            d.state().pages[GAP_PAGE].cells(),
            [0, 1, 2, 4, 5, 6],
            "{name}: the gap stayed"
        );
    }
}

#[test]
fn p18_ideal_phone_keeps_gaps_of_untouched_pages() {
    let mut d = dev(Quirks::ideal());
    let p = correct(&mut d);
    send(&mut d, &p);
    assert_eq!(d.state().pages[GAP_PAGE].cells(), [0, 1, 2, 4, 5, 6]);
}

#[test]
fn p19_sim_catches_a_pinned_page_not_in_screen_order() {
    for (name, q) in real() {
        let mut d = dev(q);
        // `health` is pinned to cell 1 but listed last: SpringBoard reads the page back in cell order.
        let wrong = [
            "app.tidy.demo.podcasts",
            "app.tidy.demo.books",
            "app.tidy.demo.wallet",
            "app.tidy.demo.stocks",
            "app.tidy.demo.calc",
            "app.tidy.demo.health",
        ];
        let p = pin_payload(&mut d, &wrong, ("app.tidy.demo.health", 1));
        send(&mut d, &p);
        let after = read(&mut d);
        let got = page_ids(&after, GAP_PAGE);
        assert_ne!(
            got, wrong,
            "{name}: readback differs from what was sent, so verification fails"
        );
        assert_eq!(
            got[1], "app.tidy.demo.health",
            "{name}: it sits at its pinned cell"
        );

        // Sent in screen order, the same page reads back as sent.
        let mut d = dev(Quirks::ios27_2());
        let p = pin_payload(&mut d, &GAP_ORDER, ("app.tidy.demo.health", 4));
        send(&mut d, &p);
        assert_eq!(page_ids(&read(&mut d), GAP_PAGE), GAP_ORDER, "{name}");
    }
}

#[test]
fn p19_pins_with_the_wrong_grid_are_ignored() {
    let mut d = dev(Quirks::ios27_2());
    let mut p = pin_payload(&mut d, &GAP_ORDER, ("app.tidy.demo.health", 4));
    if let Some(Value::Dictionary(meta)) = p.get_mut("listMetadata") {
        for (_, e) in meta.iter_mut() {
            e.as_dictionary_mut()
                .unwrap()
                .insert("fixedLocationsGridColumns".into(), Value::from(5));
        }
    }
    let r = send(&mut d, &p);
    assert!(has_note(&r, |n| matches!(n, SetNote::PinsIgnored)));
    assert_eq!(d.state().pages[GAP_PAGE].cells(), [0, 1, 2, 3, 4, 5]);
}

// ---- P20: hidden pages become visible -------------------------------------------------------

#[test]
fn p20_sim_catches_hidden_pages_becoming_visible() {
    let mut d = dev(Quirks::ios27_2());
    d.state_mut().pages[1].hidden = true;
    let before = read(&mut d);
    assert_eq!(before.len() - 1, 3, "a hidden page reads as a normal page");
    let p = correct(&mut d);
    let r = send(&mut d, &p);
    assert!(has_note(&r, |n| matches!(
        n,
        SetNote::HiddenPagesRevealed(1)
    )));
    assert!(
        d.state().pages.iter().all(|p| !p.hidden),
        "the write made it visible"
    );
}

// ---- P25: widget reflow and unreported web clips --------------------------------------------

fn apps_state(q: Quirks, n: usize) -> SimDevice {
    let mut s = tidy_sim::SbState::empty();
    for i in 0..n {
        s.install(tidy_sim::App::user(
            &format!("app.tidy.t.a{i:02}"),
            &format!("A{i}"),
        ));
    }
    SimDevice::new(s, q)
}

fn widget_payload(apps: usize) -> (Dictionary, Vec<String>) {
    let mut w = fixture::widget_single(
        "5E7C0000-0000-4000-8000-000000000001",
        "app.tidy.t.ext",
        "app.tidy.t",
        "small",
        "SIM-W-1",
    )
    .raw;
    w.insert("uniqueIdentifier".into(), "SIM-W-1".into());
    let mut page: Vec<Value> = (0..apps)
        .map(|i| Value::Dictionary(app_item(&format!("app.tidy.t.a{i:02}"))))
        .collect();
    page.push(Value::Dictionary(w));
    let ids = page
        .iter()
        .map(|v| item_id(v.as_dictionary().unwrap()))
        .collect();
    let mut p = Dictionary::new();
    p.insert("buttonBar".into(), Value::Array(Vec::new()));
    p.insert("iconLists".into(), Value::Array(vec![Value::Array(page)]));
    p.insert("ignored".into(), Value::Array(Vec::new()));
    (p, ids)
}

#[test]
fn p25_sim_catches_widget_reflow_on_a_nearly_full_page() {
    for (name, q) in Quirks::profiles() {
        let reflows = q.widget_reflow_when_full;
        let mut d = apps_state(q, 16);
        let (p, sent) = widget_payload(16);
        let r = send(&mut d, &p);
        let got = page_ids(&read(&mut d), 0);
        if reflows {
            assert_eq!(
                got[0], "5E7C0000-0000-4000-8000-000000000001",
                "{name}: the widget moved"
            );
            assert_ne!(got, sent, "{name}");
            assert!(
                has_note(&r, |n| matches!(n, SetNote::WidgetsReflowed { .. })),
                "{name}"
            );
            // Every other icon keeps its order.
            assert_eq!(got[1..], sent[..16], "{name}");
        } else {
            assert_eq!(got, sent, "{name}");
        }
    }
}

#[test]
fn p25_sim_catches_an_unreported_web_clip_after_a_write() {
    for (name, q) in Quirks::profiles() {
        let strays = q.stray_webclip_after_write;
        let mut d = dev(q);
        let (_, raw) = web_clip(
            "00C0FFEE00000099",
            "Stray",
            "https://demo.tidy.invalid/stray",
        );
        d.state_mut().unreported_web.push(raw);
        let before = read(&mut d);
        assert!(
            !all_ids(&before).contains("00C0FFEE00000099"),
            "{name}: no read has shown it"
        );
        let p = correct(&mut d);
        send(&mut d, &p);
        let after = read(&mut d);
        assert_eq!(
            after.len(),
            before.len(),
            "{name}: the page count does not change"
        );
        assert_eq!(
            all_ids(&after).contains("00C0FFEE00000099"),
            strays,
            "{name}"
        );
    }
}

// ---- P37: an item with elementType set is not one cell --------------------------------------

#[test]
fn p37_sim_catches_app_predictions_treated_as_one_cell() {
    for (name, q) in Quirks::profiles() {
        let mut d = apps_state(q, 22);
        let pred = fixture::app_predictions("5E7C0000-0000-4000-8000-0000000000B1").raw;
        assert!(!pred.contains_key("iconType"), "{name}: no iconType custom");
        let mut page: Vec<Value> = vec![Value::Dictionary(pred)];
        page.extend((0..22).map(|i| Value::Dictionary(app_item(&format!("app.tidy.t.a{i:02}")))));
        // 23 items would fit one 24-cell page if the item took one cell. It takes 8.
        let mut p = Dictionary::new();
        p.insert("buttonBar".into(), Value::Array(Vec::new()));
        p.insert("iconLists".into(), Value::Array(vec![Value::Array(page)]));
        p.insert("ignored".into(), Value::Array(Vec::new()));
        let r = send(&mut d, &p);
        let after = read(&mut d);
        assert_eq!(after.len() - 1, 2, "{name}: it spilled to a second page");
        assert!(
            has_note(&r, |n| matches!(n, SetNote::PageOverflowSpilled(_))),
            "{name}"
        );
        assert_eq!(
            text(&after[1][0], "elementType").as_deref(),
            Some("appPredictions"),
            "{name}"
        );
    }
}

// ---- P38: `iconLists` does not make a folder ------------------------------------------------

#[test]
fn p38_sim_catches_iconlists_taken_for_a_folder() {
    for (name, q) in Quirks::profiles() {
        let carries = q.widgets_carry_empty_iconlists;
        let mut d = dev(q);
        let lists = read(&mut d);
        let weather = find(&lists, WEATHER).unwrap();
        assert_eq!(weather.contains_key("iconLists"), carries, "{name}");
        assert!(!is_folder(weather), "{name}");

        // A widget and an app that carry an empty `iconLists` stay what they are after a write.
        let mut p = correct(&mut d);
        map_items(&mut p, |i| {
            if matches!(item_id(i).as_str(), WEATHER | "app.tidy.demo.maps") {
                i.insert("iconLists".into(), Value::Array(Vec::new()));
            }
        });
        send(&mut d, &p);
        let after = read(&mut d);
        assert!(!is_folder(find(&after, WEATHER).unwrap()), "{name}");
        let maps = find(&after, "app.tidy.demo.maps").unwrap();
        assert!(!is_folder(maps), "{name}: still an app");
        assert_eq!(all_ids(&after), all_ids(&lists), "{name}: nothing was lost");
        assert!(app_ids(&after).contains("app.tidy.demo.maps"), "{name}");
    }
}
