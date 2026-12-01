//! One test per testable pitfall (O§13). Each has two sides:
//!
//! - `pNN_sim_catches_*`: a deliberately wrong payload, made by editing a correct one, shows the
//!   hazard in the sim. This proves the oracle still bites on this data.
//! - `pNN_tidy_avoids_*`: the real `validate` and `build_payload` pass on the same profile.
//!
//! The phone is the Demo seed of `tidy-sim`, each widget on a page of its own (K8), with the
//! strict-date oracle on. All ids are fake.

#[path = "common/sim_kit.rs"]
mod sim_kit;

use std::fmt::Write as _;
use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use sim_kit::{inventory, is_failure, payload, plan, read, send, udid, uuids, widgets_alone};
use tidy_core::{
    Cell, DatePrecision, Grid, HelperList, ItemId, Layout, Page, PageUuid, Pins, PlistFormat,
    RawInventory, RawReply, Rejection, Session, Source, Tile, Validated, Violation, WebItemRemoval,
    WireFlags, WriteContext, build_payload, decode_inventory, frame_set_icon_state, validate,
};
use tidy_sim::fixture::demo;
use tidy_sim::{Quirks, Reject, SetNote, SetOutcome, SimDevice};

fn dev(q: &Quirks) -> SimDevice {
    SimDevice::new(
        widgets_alone(demo()),
        Quirks {
            reject_fractional_dates: true,
            ..q.clone()
        },
    )
}

fn flags() -> WireFlags {
    WireFlags::default()
}

/// Whether an item with this display id is anywhere in the layout: the dock, a page or a folder.
fn on_screen(l: &Layout, id: &str) -> bool {
    let want = ItemId::Display(tidy_core::DisplayId::parse(id).unwrap());
    let folder = |f: &tidy_core::Folder| f.icons().any(|i| *i.id() == want);
    let dock = l.dock().iter().any(|t| match t {
        tidy_core::DockTile::Icon(i) => *i.id() == want,
        tidy_core::DockTile::Folder(f) => folder(f),
    });
    dock || l.pages().iter().flat_map(|p| p.tiles()).any(|t| match t {
        Tile::Folder(f) => folder(f),
        other => other.id() == want,
    })
}

/// Send a state the way a payload goes out, but with a hand-made `iconState`.
fn send_state(d: &mut SimDevice, state: &Value) -> Vec<SetNote> {
    let framed = frame_set_icon_state(state, PlistFormat::Xml).expect("frames");
    match d.set_icon_state(&framed).outcome {
        SetOutcome::Applied(notes) => notes,
        SetOutcome::Rejected(why) => panic!("rejected: {why:?}"),
    }
}

fn state_of(p: &tidy_core::WirePayload) -> Dictionary {
    p.state().as_dictionary().expect("dict form").clone()
}

fn pages_mut(state: &mut Dictionary) -> &mut Vec<Value> {
    match state.get_mut("iconLists") {
        Some(Value::Array(a)) => a,
        _ => panic!("no iconLists"),
    }
}

fn every_item(state: &mut Dictionary, f: &mut dyn FnMut(&mut Dictionary)) {
    fn walk(v: &mut Value, f: &mut dyn FnMut(&mut Dictionary)) {
        match v {
            Value::Array(a) => a.iter_mut().for_each(|x| walk(x, f)),
            Value::Dictionary(d) => {
                f(d);
                if let Some(l) = d.get_mut("iconLists") {
                    walk(l, f);
                }
            }
            _ => {}
        }
    }
    for p in pages_mut(state) {
        walk(p, f);
    }
}

fn names(notes: &[SetNote]) -> String {
    format!("{notes:?}")
}

// ---- P1: list form re-adds apps ----------------------------------------------------------------

#[test]
fn p01_sim_catches_list_form() {
    let mut d = dev(&Quirks::ios26_6());
    let src = read(&mut d);
    let inv = inventory(&d);
    let built = payload(&src, &inv, src.layout(), flags()).unwrap();
    let st = state_of(&built);
    let mut lists = vec![st.get("buttonBar").unwrap().clone()];
    lists.extend(
        st.get("iconLists")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .cloned(),
    );
    let notes = send_state(&mut d, &Value::Array(lists));
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, SetNote::ListFormReadded(_))),
        "{}",
        names(&notes)
    );
}

#[test]
fn p01_tidy_avoids_list_form_readd() {
    let mut d = dev(&Quirks::ios26_6());
    let src = read(&mut d);
    let inv = inventory(&d);
    let library = d.state().library();
    assert!(!library.is_empty(), "the Demo has an App Library");
    let built = payload(&src, &inv, src.layout(), flags()).unwrap();
    assert!(built.state().as_dictionary().is_some(), "dictionary form");
    let notes = send(&mut d, &built);
    assert!(notes.iter().all(|n| !is_failure(n)), "{}", names(&notes));
    assert_eq!(
        d.state().library(),
        library,
        "nothing came back from the library"
    );
}

// ---- P2 to P4: ignored must list every eligible app --------------------------------------------

#[test]
fn p02_p04_sim_catches_a_short_ignored_list() {
    let mut d = dev(&Quirks::ios26_6());
    let src = read(&mut d);
    let inv = inventory(&d);
    let built = payload(&src, &inv, src.layout(), flags()).unwrap();
    for gone in ["app.tidy.demo.newgame", "app.tidy.system.diagnostics"] {
        let mut st = state_of(&built);
        let Some(Value::Array(ign)) = st.get_mut("ignored") else {
            panic!("no ignored")
        };
        let before = ign.len();
        ign.retain(|v| v.as_string() != Some(gone));
        assert_eq!(ign.len(), before - 1, "{gone} is in ignored");
        let mut bad = d.clone();
        let notes = send_state(&mut bad, &Value::Dictionary(st));
        assert!(
            notes.iter().any(
                |n| matches!(n, SetNote::UnaccountedReadded(ids) if ids.iter().any(|i| i == gone))
            ),
            "{gone}: {}",
            names(&notes)
        );
    }
}

#[test]
fn p02_p04_tidy_avoids_a_short_ignored_list() {
    for q in [Quirks::ios26_6(), Quirks::ios27_2()] {
        let mut d = dev(&q);
        let src = read(&mut d);
        let inv = inventory(&d);
        let built = payload(&src, &inv, src.layout(), flags()).unwrap();
        let listed: Vec<&str> = built
            .ignored()
            .iter()
            .map(tidy_core::DisplayId::as_str)
            .collect();
        // A downloading placeholder (P3), a hidden app (C1) and an App Library app.
        assert!(listed.contains(&"app.tidy.demo.newgame"));
        assert!(listed.contains(&"app.tidy.system.diagnostics"));
        let notes = send(&mut d, &built);
        assert!(notes.iter().all(|n| !is_failure(n)), "{}", names(&notes));
    }
}

#[test]
fn p03_an_inventory_without_placeholders_is_refused() {
    // `idevice::get_apps` cannot ask for placeholders (P34). Such an inventory misses them, so
    // `ignored` would be short and SpringBoard would put them on a page. The demo phone has a
    // placeholder on its screen, which that inventory does not list: K4 refuses the write.
    let mut d = dev(&Quirks::ios26_6());
    let src = read(&mut d);
    let raw = tidy_core::RawMessage::parse(Bytes::from(
        d.lookup(&tidy_sim::LookupOptions::without_placeholders()),
    ))
    .unwrap();
    let short = decode_inventory(
        &RawInventory::new(raw.clone(), &raw).unwrap(),
        &HelperList::default(),
    )
    .unwrap();
    let full = inventory(&d);
    assert!(short.len() < full.len());
    let refused = payload(&src, &short, src.layout(), flags()).unwrap_err();
    assert!(refused.contains("is not installed (P4)"), "{refused}");
    assert!(payload(&src, &full, src.layout(), flags()).is_ok());
}

// ---- P5: a folder with iconType folder vanishes ------------------------------------------------

#[test]
fn p05_sim_catches_an_icontype_folder() {
    let mut d = dev(&Quirks::ios26_6());
    let src = read(&mut d);
    let inv = inventory(&d);
    let built = payload(&src, &inv, src.layout(), flags()).unwrap();
    let mut st = state_of(&built);
    let mut changed = 0;
    every_item(&mut st, &mut |item| {
        if item.get("listType").and_then(Value::as_string) == Some("folder") {
            item.remove("listType");
            item.insert("iconType".to_owned(), Value::String("folder".to_owned()));
            changed += 1;
        }
    });
    assert!(changed > 0, "the Demo has folders");
    let notes = send_state(&mut d, &Value::Dictionary(st));
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, SetNote::FolderMarkerDropped { .. })),
        "{}",
        names(&notes)
    );
}

#[test]
fn p05_tidy_avoids_an_icontype_folder() {
    // A read in the old form: `iconType: folder`, no `listType`. The payload says `listType`, drops
    // `iconType`, and keeps every other key in the order of the read.
    let reply = xml_state(
        &[],
        &[vec![
            "<dict><key>displayName</key><string>Group</string><key>iconType</key>\
             <string>folder</string><key>x-extra</key><integer>7</integer>\
             <key>iconLists</key><array><array>\
             <dict><key>bundleIdentifier</key><string>x.one</string>\
             <key>displayIdentifier</key><string>x.one</string></dict>\
             </array></array></dict>"
                .to_owned(),
        ]],
    );
    let built = build_from_xml(&reply, &["x.one"]).unwrap();
    let st = state_of(&built);
    let folder = st.get("iconLists").unwrap().as_array().unwrap()[0]
        .as_array()
        .unwrap()[0]
        .as_dictionary()
        .unwrap()
        .clone();
    assert!(!folder.contains_key("iconType"));
    assert_eq!(
        folder.get("listType").and_then(Value::as_string),
        Some("folder")
    );
    let keys: Vec<&String> = folder.keys().collect();
    assert_eq!(keys, ["displayName", "x-extra", "iconLists", "listType"]);
}

// ---- P9: offloaded icons ---------------------------------------------------------------------

#[test]
fn p09_tidy_avoids_a_wrong_offloaded_form() {
    // Put the offloaded app back from the library: it goes out as `{displayIdentifier}` only.
    let mut d = dev(&Quirks::ios26_6());
    let src = read(&mut d);
    let inv = inventory(&d);
    let id = "app.tidy.demo.sketchpad";
    let mut session = Session::read(
        &src.reply,
        Arc::new(Grid::default()),
        &tidy_core::Looks::new(),
    )
    .unwrap()
    .0;
    let on_screen = on_screen(src.layout(), id);
    if on_screen {
        let item = ItemId::Display(tidy_core::DisplayId::parse(id).unwrap());
        session.to_library(&item).unwrap();
    }
    let target = session.layout().clone();
    let built = payload(&src, &inv, &target, flags()).unwrap();
    assert!(built.ignored().iter().any(|i| i.as_str() == id));
    let first = Layout::from_library(
        &target,
        inv.library_icon(id).unwrap(),
        tidy_core::Place {
            container: tidy_core::Container::Page(target.pages()[0].key()),
            index: 0,
        },
    )
    .unwrap();
    let back = payload(&src, &inv, &first, flags()).unwrap();
    let mut seen = false;
    for page in back
        .state()
        .as_dictionary()
        .unwrap()
        .get("iconLists")
        .unwrap()
        .as_array()
        .unwrap()
    {
        for item in page
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_dictionary)
        {
            if item.get("displayIdentifier").and_then(Value::as_string) == Some(id) {
                seen = true;
                assert!(!item.contains_key("bundleIdentifier"), "{item:?}");
            }
        }
    }
    assert!(seen);
    let notes = send(&mut d, &back);
    assert!(notes.iter().all(|n| !is_failure(n)), "{}", names(&notes));
}

// ---- P10: web items cannot leave ---------------------------------------------------------------

fn without_web_clips(l: &Layout) -> Layout {
    let pages: Vec<Arc<Page>> = l
        .pages()
        .iter()
        .map(|p| {
            let tiles: Vec<Tile> = p
                .tiles()
                .iter()
                .filter(|t| !matches!(t, Tile::Icon(i) if matches!(i.kind(), tidy_core::IconKind::WebClip)))
                .cloned()
                .collect();
            Arc::new(Page::new(p.key(), tiles, Pins::default()))
        })
        .collect();
    Layout::new(l.grid().clone(), Arc::new(l.dock().to_vec()), pages).unwrap()
}

/// Display ids of the web clips of a layout.
fn clip_ids(l: &Layout) -> Vec<String> {
    l.pages()
        .iter()
        .flat_map(|p| p.tiles())
        .filter_map(|t| match t {
            Tile::Icon(i) if matches!(i.kind(), tidy_core::IconKind::WebClip) => match i.id() {
                ItemId::Display(d) => Some(d.as_str().to_owned()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[test]
fn p10_sim_catches_a_missing_web_clip() {
    let mut d = dev(&Quirks::ios27_2());
    let src = read(&mut d);
    let inv = inventory(&d);
    let target = without_web_clips(src.layout());
    // Skip validation: build the bytes with the switch that lets it go, then drop it from
    // `ignored` by hand. The phone puts the clip back (W8).
    let allowed = WireFlags {
        web_item_removal: WebItemRemoval::IgnoredList,
        ..flags()
    };
    let built = payload(&src, &inv, &target, allowed).unwrap();
    let mut st = state_of(&built);
    let Some(Value::Array(ign)) = st.get_mut("ignored") else {
        panic!()
    };
    let clips = clip_ids(src.layout());
    assert!(!clips.is_empty(), "the Demo has a web clip");
    ign.retain(|v| !v.as_string().is_some_and(|s| clips.iter().any(|c| c == s)));
    let notes = send_state(&mut d, &Value::Dictionary(st));
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, SetNote::WebItemReturned { .. })),
        "{}",
        names(&notes)
    );
}

#[test]
fn p10_tidy_avoids_a_missing_web_clip() {
    let mut d = dev(&Quirks::ios27_2());
    let src = read(&mut d);
    let inv = inventory(&d);
    let target = without_web_clips(src.layout());
    let r = plan(&src, &inv, &target, flags()).unwrap_err();
    assert!(
        r.violations()
            .iter()
            .all(|v| matches!(v, Violation::WebItemRemoved(_))),
        "{r}"
    );
    assert_ne!(r.violations().len(), 0);
    // The same layout with the HM switch: allowed, and the clip id goes into `ignored` (OQ7).
    let allowed = WireFlags {
        web_item_removal: WebItemRemoval::IgnoredList,
        ..flags()
    };
    let built = payload(&src, &inv, &target, allowed).unwrap();
    let clips = clip_ids(src.layout());
    assert_ne!(clips.len(), 0);
    for c in &clips {
        assert!(built.ignored().iter().any(|i| i.as_str() == c), "{c}");
    }
}

// ---- P11: helpers -------------------------------------------------------------------------------

#[test]
fn p11_sim_catches_a_helper_on_a_page() {
    let mut d = dev(&Quirks::ios26_6());
    let src = read(&mut d);
    let inv = inventory(&d);
    let built = payload(&src, &inv, src.layout(), flags()).unwrap();
    let mut st = state_of(&built);
    let helper = "app.tidy.system.helper.aegir";
    let mut item = Dictionary::new();
    item.insert("bundleIdentifier".to_owned(), helper.into());
    item.insert("displayIdentifier".to_owned(), helper.into());
    let Value::Array(first) = &mut pages_mut(&mut st)[0] else {
        panic!()
    };
    first.push(Value::Dictionary(item));
    let notes = send_state(&mut d, &Value::Dictionary(st));
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, SetNote::HelperDropped(id) if id == helper)),
        "{}",
        names(&notes)
    );
}

#[test]
fn p11_tidy_avoids_a_helper_on_a_page() {
    let mut d = dev(&Quirks::ios26_6());
    let src = read(&mut d);
    let inv = inventory(&d);
    let helper = "app.tidy.system.helper.aegir";
    let icon = inv.library_icon(helper).expect("the Demo has helper apps");
    let l = src.layout();
    let to = tidy_core::Place {
        container: tidy_core::Container::Page(l.pages()[0].key()),
        index: 0,
    };
    let target = l.from_library(icon, to).unwrap();
    let r = plan(&src, &inv, &target, flags()).unwrap_err();
    assert!(
        matches!(r.violations(), [Violation::HelperPlaced(_)]),
        "{r}"
    );
    // The helper list marks an app that carries no `hidden` tag. The app starts in the App
    // Library, so the branch runs: placed, it is a plain app; listed as a helper, it is refused.
    let journal = "app.tidy.demo.journal";
    assert!(
        !on_screen(l, journal),
        "the Demo keeps {journal} off the screen"
    );
    let plain = l
        .from_library(inv.library_icon(journal).unwrap(), to)
        .unwrap();
    plan(&src, &inv, &plain, flags()).expect("an unlisted app may go on a page");
    let listed = HelperList::new([tidy_core::BundleId::parse(journal).unwrap()]);
    let inv2 = sim_kit::inventory_with(&d, &listed);
    let t = l
        .from_library(inv2.library_icon(journal).unwrap(), to)
        .unwrap();
    let r = plan(&src, &inv2, &t, flags()).unwrap_err();
    assert!(
        matches!(r.violations(), [Violation::HelperPlaced(_)]),
        "{r}"
    );
}

// ---- P12: single widget ids ---------------------------------------------------------------------

fn single_widget(d: &SimDevice) -> (String, String) {
    for icon in d.state().all_icons() {
        if let tidy_sim::IconKind::Widget(w) = &icon.kind
            && let (false, Some(uid)) = (w.stack, &w.uid)
        {
            return (icon.id.clone(), uid.clone());
        }
    }
    panic!("the Demo has a configured single widget");
}

#[test]
fn p12_sim_catches_a_widget_without_unique_identifier() {
    let mut d = dev(&Quirks::ios26_6());
    let (id, _) = single_widget(&d);
    let src = read(&mut d);
    let inv = inventory(&d);
    let built = payload(&src, &inv, src.layout(), flags()).unwrap();
    let mut st = state_of(&built);
    every_item(&mut st, &mut |item| {
        if item.get("displayIdentifier").and_then(Value::as_string) == Some(&id) {
            item.remove("uniqueIdentifier");
        }
    });
    let notes = send_state(&mut d, &Value::Dictionary(st));
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, SetNote::WidgetIdReassigned { id: w } if *w == id)),
        "{}",
        names(&notes)
    );
}

#[test]
fn p12_tidy_avoids_a_widget_without_unique_identifier() {
    let mut d = dev(&Quirks::ios26_6());
    let (id, uid) = single_widget(&d);
    let src = read(&mut d);
    let inv = inventory(&d);
    let built = payload(&src, &inv, src.layout(), flags()).unwrap();
    let mut found = false;
    for page in built
        .state()
        .as_dictionary()
        .unwrap()
        .get("iconLists")
        .unwrap()
        .as_array()
        .unwrap()
    {
        for item in page
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_dictionary)
        {
            if item.get("displayIdentifier").and_then(Value::as_string) == Some(&id) {
                found = true;
                assert_eq!(
                    item.get("uniqueIdentifier").and_then(Value::as_string),
                    Some(uid.as_str())
                );
            }
        }
    }
    assert!(found);
    let notes = send(&mut d, &built);
    assert!(notes.iter().all(|n| !is_failure(n)), "{}", names(&notes));
    let back = read(&mut d);
    let selected = back
        .layout()
        .pages()
        .iter()
        .flat_map(|p| p.tiles())
        .find_map(|t| match t {
            Tile::Widget(w) if w.display().as_str() == id => Some(w.body().clone()),
            _ => None,
        })
        .unwrap();
    assert!(matches!(
        selected,
        tidy_core::WidgetBody::Single { selected: Some(s), .. } if s.as_str() == &*uid
    ));
}

// ---- P15 and P16: limits against the fresh grid ------------------------------------------------

#[test]
fn p15_p16_tidy_avoids_limits_of_a_different_grid() {
    let d = {
        let mut d = dev(&Quirks::ios26_6());
        let _ = d.get_icon_state();
        d
    };
    let mut d2 = d.clone();
    let src = read(&mut d2);
    let inv = inventory(&d2);
    let pages = src.layout().pages().len();
    assert!(pages >= 2);
    let udid = udid();
    let fresh = Grid {
        max_pages: 1,
        dock_slots: 1,
        folder_page_slots: 1,
        ..Grid::default()
    };
    let r = validate(
        src.layout(),
        &WriteContext {
            source: Source::of(&udid, &src.session),
            inventory: &inv,
            grid: &fresh,
            flags: &flags(),
        },
    )
    .unwrap_err();
    let v = r.violations();
    assert!(
        v.iter()
            .any(|x| matches!(x, Violation::TooManyPages { .. })),
        "{r}"
    );
    assert!(
        v.iter().any(|x| matches!(x, Violation::DockFull { .. })),
        "{r}"
    );
    assert!(
        v.iter()
            .any(|x| matches!(x, Violation::FolderPageOverflow(_))),
        "{r}"
    );
}

// ---- P18, P19: pins keep gaps -------------------------------------------------------------------

fn pins_of_the_gapped_page(d: &SimDevice) -> (usize, Vec<(String, u8)>) {
    let cols = d.state().grid.cols();
    let (i, page) = d
        .state()
        .pages
        .iter()
        .enumerate()
        .find(|(_, p)| p.has_gap(cols) && !p.pins.is_empty())
        .expect("the Demo has a page with a gap");
    // A gap is kept by pinning every icon of the page at its cell.
    (
        i,
        page.slots
            .iter()
            .map(|s| (s.icon.id.clone(), s.cell))
            .collect(),
    )
}

#[test]
fn p18_sim_catches_closed_gaps() {
    let mut d = dev(&Quirks::ios26_6());
    let (page, _) = pins_of_the_gapped_page(&d);
    let src = read(&mut d);
    let inv = inventory(&d);
    let built = payload(&src, &inv, src.layout(), flags()).unwrap();
    let notes = send(&mut d, &built);
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, SetNote::GapsClosed { page: p } if *p == page)),
        "{}",
        names(&notes)
    );
}

#[test]
fn p18_p19_tidy_avoids_closed_gaps() {
    let mut d = dev(&Quirks::ios26_6());
    let (page, pins) = pins_of_the_gapped_page(&d);
    let cells_before: Vec<u8> = d.state().pages[page].cells();
    let src = read(&mut d);
    let inv = inventory(&d);
    let mut target = src.layout().clone();
    for (id, cell) in &pins {
        let item = ItemId::Display(tidy_core::DisplayId::parse(id).unwrap());
        target = target.pin(&item, Cell::new(*cell).unwrap()).unwrap();
    }
    let v = plan(&src, &inv, &target, flags()).unwrap();
    assert!(
        v.warnings()
            .iter()
            .any(|w| matches!(w, tidy_core::Warning::PinsUnverifiable))
    );
    let built = build_payload(&v, &inv, &mut uuids()).unwrap();
    assert_eq!(built.page_uuids().len(), target.pages().len());
    let notes = send(&mut d, &built);
    assert!(
        !notes
            .iter()
            .any(|n| matches!(n, SetNote::GapsClosed { page: p } if *p == page)),
        "{}",
        names(&notes)
    );
    assert_eq!(
        d.state().pages[page].cells(),
        cells_before,
        "the gap stayed"
    );
}

// ---- P33: dates -----------------------------------------------------------------------------------

#[test]
fn p33_sim_catches_fractional_dates() {
    let mut d = dev(&Quirks::ios26_6());
    let src = read(&mut d);
    let inv = inventory(&d);
    let as_read = WireFlags {
        date_precision: DatePrecision::AsRead,
        ..flags()
    };
    let built = payload(&src, &inv, src.layout(), as_read).unwrap();
    assert_eq!(
        d.set_icon_state(built.framed()).outcome,
        SetOutcome::Rejected(Reject::FractionalDate)
    );
}

#[test]
fn p33_tidy_avoids_fractional_dates() {
    for format in [PlistFormat::Xml, PlistFormat::Binary] {
        let mut d = dev(&Quirks::ios26_6());
        let src = read(&mut d);
        let inv = inventory(&d);
        let f = WireFlags {
            plist_format: format,
            ..flags()
        };
        let built = payload(&src, &inv, src.layout(), f).unwrap();
        assert!(matches!(
            d.set_icon_state(built.framed()).outcome,
            SetOutcome::Applied(_)
        ));
    }
}

// ---- P37, G3: pages and layouts that stay as they are ----------------------------------------------

fn app_xml(id: &str) -> String {
    format!(
        "<dict><key>bundleIdentifier</key><string>{id}</string>\
         <key>displayIdentifier</key><string>{id}</string></dict>"
    )
}

fn xml_doc(body: &str) -> RawReply {
    sim_kit::xml_reply(&doc(body))
}

fn doc(body: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">{body}</plist>")
}

/// An inventory message from XML: `RawInventory` takes a protocol message, XML or binary.
fn xml_doc_message(body: &str) -> tidy_core::RawMessage {
    sim_kit::xml_message(&doc(body))
}

/// `[dock, page...]` from item XML.
fn xml_state(dock: &[&str], pages: &[Vec<String>]) -> RawReply {
    let list = |items: &[String]| format!("<array>{}</array>", items.concat());
    let dock_items: Vec<String> = dock.iter().map(|d| app_xml(d)).collect();
    let mut body = format!("<array>{}", list(&dock_items));
    for p in pages {
        body.push_str(&list(p));
    }
    body.push_str("</array>");
    xml_doc(&body)
}

fn xml_inventory(ids: &[&str]) -> tidy_core::Inventory {
    let entries = ids.iter().fold(String::new(), |mut out, id| {
        let _ = write!(
            out,
            "<key>{id}</key><dict><key>CFBundleIdentifier</key><string>{id}</string>\
             <key>ApplicationType</key><string>User</string></dict>"
        );
        out
    });
    let raw = xml_doc_message(&format!(
        "<dict><key>Status</key><string>Complete</string>\
         <key>LookupResult</key><dict>{entries}</dict></dict>"
    ));
    decode_inventory(
        &RawInventory::new(raw.clone(), &raw).unwrap(),
        &HelperList::default(),
    )
    .unwrap()
}

fn validated(
    session: &Session,
    inv: &tidy_core::Inventory,
    target: &Layout,
) -> Result<Validated, Rejection> {
    let u = udid();
    validate(
        target,
        &WriteContext {
            source: Source::of(&u, session),
            inventory: inv,
            grid: &Grid::default(),
            flags: &flags(),
        },
    )
}

fn build_from_xml(reply: &RawReply, ids: &[&str]) -> Result<tidy_core::WirePayload, String> {
    let session = Session::read(reply, Arc::new(Grid::default()), &tidy_core::Looks::new())
        .unwrap()
        .0;
    let inv = xml_inventory(ids);
    let v = validated(&session, &inv, session.base()).map_err(|r| r.to_string())?;
    build_payload(&v, &inv, &mut uuids()).map_err(|e| e.to_string())
}

#[test]
fn p37_tidy_avoids_changing_a_locked_page() {
    // A bare string locks a page (G3), but it reads back as a dictionary, so such a page can
    // never go out as read (K1, round 3).
    let with_string = xml_state(
        &["x.dock"],
        &[
            vec![app_xml("x.one")],
            vec![app_xml("x.two"), "<string>x.bare</string>".to_owned()],
        ],
    );
    let err = build_from_xml(&with_string, &["x.dock", "x.one", "x.two", "x.bare"]).unwrap_err();
    assert!(err.contains("locked page #2"), "{err}");

    // Page 2 is locked another way: the session decoded it with 2 folder slots, the phone's
    // grid now has 9, so its folder of 3 is over the model and in the form SpringBoard keeps.
    let folder = format!(
        "<dict><key>displayName</key><string>Fake</string><key>iconLists</key><array><array>\
         {}{}{}</array></array><key>listType</key><string>folder</string></dict>",
        app_xml("x.bare"),
        app_xml("x.f1"),
        app_xml("x.f2")
    );
    let reply = xml_state(
        &["x.dock"],
        &[
            vec![app_xml("x.one")],
            vec![app_xml("x.two"), folder],
            vec![app_xml("x.three")],
        ],
    );
    let narrow = Arc::new(Grid {
        folder_page_slots: 2,
        ..Grid::default()
    });
    let ids = [
        "x.dock", "x.one", "x.two", "x.three", "x.bare", "x.f1", "x.f2", "x.lib",
    ];
    let session = Session::read(&reply, narrow, &tidy_core::Looks::new())
        .unwrap()
        .0;
    let inv = xml_inventory(&ids);
    let v = validated(&session, &inv, session.base()).unwrap();
    let built = build_payload(&v, &inv, &mut uuids()).unwrap();
    let st = state_of(&built);
    let want = reply.value().as_array().unwrap();
    // The locked page goes out item for item.
    assert_eq!(st.get("iconLists").unwrap().as_array().unwrap()[1], want[2]);
    let ignored: Vec<&str> = built
        .ignored()
        .iter()
        .map(tidy_core::DisplayId::as_str)
        .collect();
    assert_eq!(ignored, ["x.lib"]);

    // A target that changes the locked page, or drops it, is refused.
    let base = session.base();
    let locked = &base.pages()[1];
    assert!(locked.lock().is_some());
    let unlocked = Arc::new(Page::new(
        locked.key(),
        locked.tiles().to_vec(),
        Pins::default(),
    ));
    let mut pages = base.pages().to_vec();
    pages[1] = unlocked;
    // The phone's grid: the folder of 3 fits it, so the page can be unlocked.
    let wide = Arc::new(Grid::default());
    let changed = Layout::new(wide, Arc::new(base.dock().to_vec()), pages).unwrap();
    let r = validated(&session, &inv, &changed).unwrap_err();
    assert!(
        r.violations()
            .contains(&Violation::PageLocked(locked.key())),
        "{r}"
    );
    let mut pages = base.pages().to_vec();
    pages.remove(1);
    let dropped = Layout::new(base.grid().clone(), Arc::new(base.dock().to_vec()), pages).unwrap();
    let r = validated(&session, &inv, &dropped).unwrap_err();
    assert!(
        r.violations()
            .contains(&Violation::PageLocked(locked.key())),
        "{r}"
    );
}

#[test]
fn g3_tidy_refuses_a_layout_of_an_unknown_shape() {
    // A top-level key tidy does not know: the layout is view-only.
    let reply = xml_doc(&format!(
        "<dict><key>buttonBar</key><array/><key>iconLists</key><array><array>{}</array></array>\
         <key>ignored</key><array/><key>today</key><dict/></dict>",
        app_xml("x.one")
    ));
    let err = build_from_xml(&reply, &["x.one"]).unwrap_err();
    assert!(err.contains("view-only"), "{err}");
}

#[test]
fn g3_tidy_refuses_a_dock_over_the_grid() {
    let reply = xml_state(
        &["x.1", "x.2", "x.3", "x.4", "x.5"],
        &[vec![app_xml("x.one")]],
    );
    let err = build_from_xml(&reply, &["x.1", "x.2", "x.3", "x.4", "x.5", "x.one"]).unwrap_err();
    assert!(err.contains("view-only"), "{err}");
}

#[test]
fn page_ids_come_from_the_caller() {
    // No pins: no ids, and the closure is not called.
    let reply = xml_state(&[], &[vec![app_xml("x.one")]]);
    let session = Session::read(&reply, Arc::new(Grid::default()), &tidy_core::Looks::new())
        .unwrap()
        .0;
    let inv = xml_inventory(&["x.one"]);
    let v = validated(&session, &inv, session.base()).unwrap();
    let mut calls = 0;
    let built = build_payload(&v, &inv, &mut || {
        calls += 1;
        PageUuid::parse("0000AAAA-0000-4000-8000-000000000001").unwrap()
    })
    .unwrap();
    assert_eq!(calls, 0);
    assert_eq!(built.page_uuids().len(), 0);
    assert!(
        !built
            .state()
            .as_dictionary()
            .unwrap()
            .contains_key("listMetadata")
    );

    // A changed inventory is refused.
    let other = xml_inventory(&["x.one", "x.new"]);
    assert_eq!(
        build_payload(&v, &other, &mut uuids()).unwrap_err(),
        tidy_core::PayloadError::InventoryChanged
    );
}
