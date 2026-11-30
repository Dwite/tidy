//! The oracle must make a wrong payload visible: through a different readback, or through an error from
//! the sim when the spec states no phone behaviour a readback could show.
#![allow(clippy::too_many_lines, clippy::many_single_char_names)]

mod common;

use common::{
    all_ids, app_item, correct_payload, find, ignored_mut, is_widget, map_items, read, send, xml,
};
use plist::{Dictionary, Value};
use tidy_sim::fixture::demo;
use tidy_sim::{App, Quirks, Reject, SbState, SetNote, SetOutcome, SimDevice};

const DIAGNOSTICS: &str = "app.tidy.system.diagnostics";
const MAPS: &str = "app.tidy.demo.maps";
const WEATHER: &str = "6F1C0000-0000-4000-8000-000000000001";

fn real() -> [(&'static str, Quirks); 3] {
    [
        ("ios26_6", Quirks::ios26_6()),
        ("ios27_0", Quirks::ios27_0()),
        ("ios27_2", Quirks::ios27_2()),
    ]
}

fn rejected(outcome: &SetOutcome) -> Option<&Reject> {
    match outcome {
        SetOutcome::Rejected(r) => Some(r),
        SetOutcome::Applied(_) => None,
    }
}

// ---- the installed-app partition: on screen + ignored = installed User and System apps ---------

#[test]
fn omitting_a_hidden_app_from_ignored_changes_the_readback() {
    for (name, q) in real() {
        let mut d = SimDevice::new(demo(), q);
        let before = read(&mut d);
        let mut p = correct_payload(&mut d);
        ignored_mut(&mut p).retain(|v| v.as_string() != Some(DIAGNOSTICS));
        let r = send(&mut d, &p);
        assert!(
            common::has_note(
                &r,
                |n| matches!(n, SetNote::UnaccountedReadded(ids) if ids.contains(&DIAGNOSTICS.to_owned()))
            ),
            "{name}"
        );
        let after = read(&mut d);
        assert!(
            all_ids(&after).contains(DIAGNOSTICS),
            "{name}: the hidden app the payload left out is on a page"
        );
        assert_ne!(after, before, "{name}");
    }
}

#[test]
fn the_ideal_phone_accepts_either_hidden_app_policy() {
    let mut d = SimDevice::new(demo(), Quirks::ideal());
    let before = all_ids(&read(&mut d));
    let mut p = correct_payload(&mut d);
    ignored_mut(&mut p).retain(|v| v.as_string() != Some(DIAGNOSTICS));
    send(&mut d, &p);
    assert_eq!(all_ids(&read(&mut d)), before);
}

#[test]
fn an_on_screen_app_listed_in_ignored_leaves_the_screen() {
    for (name, q) in real() {
        let mut d = SimDevice::new(demo(), q);
        let before = read(&mut d);
        assert!(all_ids(&before).contains(MAPS), "{name}: on screen before");
        let mut p = correct_payload(&mut d);
        ignored_mut(&mut p).push(MAPS.into());
        let r = send(&mut d, &p);
        assert!(
            common::has_note(
                &r,
                |n| matches!(n, SetNote::OverlapIgnored(id) if id == MAPS)
            ),
            "{name}"
        );
        let after = read(&mut d);
        assert!(
            !all_ids(&after).contains(MAPS),
            "{name}: `ignored` won, the readback shows the bad partition"
        );
        assert!(d.state().library().contains(MAPS), "{name}");
    }
}

/// 15 full pages of apps and three apps that are on no page. The page cap must not hide the apps that
/// SpringBoard puts back.
fn fifteen_full_pages(q: Quirks) -> (SimDevice, Dictionary, Vec<String>) {
    let mut s = SbState::empty();
    let n = 15 * 24 + 3;
    let ids: Vec<String> = (0..n).map(|i| format!("app.tidy.t.a{i:03}")).collect();
    for id in &ids {
        s.install(App::user(id, id));
    }
    let pages: Vec<Value> = ids[..15 * 24]
        .chunks(24)
        .map(|c| Value::Array(c.iter().map(|id| Value::Dictionary(app_item(id))).collect()))
        .collect();
    let mut p = Dictionary::new();
    p.insert("buttonBar".into(), Value::Array(Vec::new()));
    p.insert("iconLists".into(), Value::Array(pages));
    p.insert(
        "ignored".into(),
        Value::Array(ids[15 * 24..].iter().cloned().map(Value::String).collect()),
    );
    (SimDevice::new(s, q), p, ids[15 * 24..].to_vec())
}

#[test]
fn a_full_fifteenth_page_does_not_hide_re_added_apps() {
    for (name, q) in real() {
        let (mut d, p, library) = fifteen_full_pages(q.clone());
        send(&mut d, &p);
        assert_eq!(read(&mut d).len() - 1, 15, "{name}: the correct write");

        let (mut d, mut p, library2) = fifteen_full_pages(q);
        assert_eq!(library, library2);
        p.remove("ignored");
        send(&mut d, &p);
        let after = read(&mut d);
        let ids = all_ids(&after);
        for id in &library {
            assert!(ids.contains(id), "{name}: {id} came back to a page");
        }
        assert_eq!(after.len() - 1, 16, "{name}: on a 16th page");
    }
}

// ---- only `setIconState` writes -------------------------------------------------------------

fn framed(body: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
    out.extend(body);
    out
}

fn request(command: &str, state: Dictionary) -> Vec<u8> {
    let mut req = Dictionary::new();
    req.insert("command".into(), command.into());
    req.insert("iconState".into(), Value::Dictionary(state));
    framed(&xml(&Value::Dictionary(req)))
}

#[test]
fn a_framed_request_with_another_command_does_not_write() {
    let mut d = SimDevice::new(demo(), Quirks::ios27_2());
    let before = d.state().clone();
    let mut p = correct_payload(&mut d);
    common::page_mut(&mut p, 2).swap(0, 1);
    let r = d.set_icon_state(&request("getIconState", p.clone()));
    assert!(matches!(
        rejected(&r.outcome),
        Some(Reject::NotSetIconState(Some(c))) if c == "getIconState"
    ));
    assert_eq!(d.state(), &before);

    let mut no_command = Dictionary::new();
    no_command.insert("iconState".into(), Value::Dictionary(p.clone()));
    let r = d.set_icon_state(&framed(&xml(&Value::Dictionary(no_command))));
    assert!(matches!(
        rejected(&r.outcome),
        Some(Reject::NotSetIconState(None))
    ));
    assert_eq!(d.state(), &before);

    let r = d.set_icon_state(&request("setIconState", p));
    assert!(rejected(&r.outcome).is_none());
    assert_ne!(d.state(), &before);
}

/// The wire carries `{command: "setIconState", iconState}`. A framed bare layout, in either plist format
/// and either form, has no command and is not a write.
#[test]
fn a_framed_bare_layout_without_a_command_does_not_write() {
    let mut d = SimDevice::new(demo(), Quirks::ios27_2());
    let before = d.state().clone();
    let mut p = correct_payload(&mut d);
    common::page_mut(&mut p, 2).swap(0, 1);
    let list = Value::Array(
        read(&mut d)
            .into_iter()
            .map(|l| Value::Array(l.into_iter().map(Value::Dictionary).collect()))
            .collect(),
    );
    for (case, body) in [
        ("xml dictionary", xml(&Value::Dictionary(p.clone()))),
        ("binary dictionary", common::binary(&Value::Dictionary(p))),
        ("xml list form", xml(&list)),
    ] {
        for bytes in [body.clone(), framed(&body)] {
            let r = d.set_icon_state(&bytes);
            assert!(
                matches!(rejected(&r.outcome), Some(Reject::NotSetIconState(None))),
                "{case}: {:?}",
                r.outcome
            );
            assert_eq!(d.state(), &before, "{case}");
        }
    }
}

// ---- C4: widget `iconLists` passes through ---------------------------------------------------

#[test]
fn a_write_that_strips_widget_iconlists_reads_back_without_them() {
    for (name, q) in Quirks::profiles() {
        let carries = q.widgets_carry_empty_iconlists;
        let mut d = SimDevice::new(demo(), q);
        let before = read(&mut d);
        let mut p = correct_payload(&mut d);
        map_items(&mut p, |i| {
            if is_widget(i) {
                i.remove("iconLists");
            }
        });
        send(&mut d, &p);
        let after = read(&mut d);
        assert!(
            !find(&after, WEATHER).unwrap().contains_key("iconLists"),
            "{name}: the sim kept the widget as received"
        );
        if carries {
            assert_ne!(
                common::without_stack_selection(&after),
                common::without_stack_selection(&before),
                "{name}: a C4 regression is visible"
            );
        }
    }
}

// ---- grids and pages that cannot hold an icon ------------------------------------------------

#[test]
fn a_widget_wider_than_the_grid_is_an_error_not_a_hang() {
    let mut s = SbState::empty();
    s.grid = tidy_sim::Grid::new(3, 6, 4, 3, 3).unwrap();
    let mut d = SimDevice::new(s, Quirks::ios27_2());
    let before = d.state().clone();
    let w = tidy_sim::fixture::widget_single(
        "5E7C0000-0000-4000-8000-000000000001",
        "app.tidy.t.ext",
        "app.tidy.t",
        "medium",
        "SIM-W-1",
    );
    let mut p = Dictionary::new();
    p.insert("buttonBar".into(), Value::Array(Vec::new()));
    p.insert(
        "iconLists".into(),
        Value::Array(vec![Value::Array(vec![Value::Dictionary(w.raw)])]),
    );
    let r = send(&mut d, &p);
    assert!(matches!(
        rejected(&r.outcome),
        Some(Reject::Unplaceable(id)) if id == "5E7C0000-0000-4000-8000-000000000001"
    ));
    assert_eq!(d.state(), &before);
}

/// An app, then a medium widget, on a 3-column page. The widget can never fit, so the write is refused
/// whether or not overflow spills: never applied with the widget silently gone.
#[test]
fn a_widget_wider_than_the_grid_after_an_app_is_an_error_with_or_without_spills() {
    const APP: &str = "app.tidy.t";
    const WIDGET: &str = "5E7C0000-0000-4000-8000-000000000002";
    for spills in [true, false] {
        let mut s = SbState::empty();
        s.grid = tidy_sim::Grid::new(3, 6, 4, 3, 3).unwrap();
        s.install(App::user(APP, "T"));
        let mut q = Quirks::ios27_2();
        q.overflow_spills = spills;
        let mut d = SimDevice::new(s, q);
        let before = d.state().clone();
        let w =
            tidy_sim::fixture::widget_single(WIDGET, "app.tidy.t.ext", APP, "medium", "SIM-W-2");
        let mut p = Dictionary::new();
        p.insert("buttonBar".into(), Value::Array(Vec::new()));
        p.insert(
            "iconLists".into(),
            Value::Array(vec![Value::Array(vec![
                Value::Dictionary(app_item(APP)),
                Value::Dictionary(w.raw),
            ])]),
        );
        let r = send(&mut d, &p);
        assert!(
            matches!(rejected(&r.outcome), Some(Reject::Unplaceable(id)) if id == WIDGET),
            "spills {spills}: {:?}",
            r.outcome
        );
        assert_eq!(d.state(), &before, "spills {spills}");
    }
}

#[test]
fn grids_that_do_not_fit_a_cell_index_are_refused() {
    assert!(tidy_sim::Grid::new(20, 20, 4, 3, 3).is_err());
    assert!(tidy_sim::Grid::new(0, 6, 4, 3, 3).is_err());
    assert!(tidy_sim::Grid::new(4, 0, 4, 3, 3).is_err());
    assert!(tidy_sim::Grid::new(4, 6, 4, 0, 3).is_err());
    assert!(tidy_sim::Grid::new(16, 16, 4, 3, 3).is_ok());
    let g = tidy_sim::Grid::new(16, 16, 4, 3, 3).unwrap();
    let items = vec![(tidy_sim::Footprint { w: 4, h: 4 }, None); 20];
    let fit = tidy_sim::place::place(g, &items);
    assert_eq!(fit.placed.len(), 16);
    assert_eq!(fit.overflow.len(), 4);
}

// ---- hostile input -------------------------------------------------------------------------

#[test]
fn deep_nesting_is_rejected_before_a_tree_is_built() {
    let mut d = SimDevice::new(demo(), Quirks::ios27_2());
    let before = d.state().clone();
    let n = 200_000;
    let mut body = String::from(r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0">"#);
    body.push_str(&"<array>".repeat(n));
    body.push_str(&"</array>".repeat(n));
    body.push_str("</plist>");
    let r = d.set_icon_state(body.as_bytes());
    assert!(matches!(rejected(&r.outcome), Some(Reject::TooDeep)));
    assert_eq!(d.state(), &before);
}

#[test]
fn too_many_nodes_are_rejected() {
    let mut d = SimDevice::new(demo(), Quirks::ios27_2());
    let before = d.state().clone();
    let page = Value::Array(vec![Value::Integer(1.into()); 1_000_000]);
    let mut p = Dictionary::new();
    p.insert("iconLists".into(), Value::Array(vec![page]));
    let r = d.set_icon_state(&common::binary(&Value::Dictionary(p)));
    assert!(matches!(rejected(&r.outcome), Some(Reject::TooLarge)));
    assert_eq!(d.state(), &before);
}
