//! One positive test per profile: a correct `{buttonBar, iconLists, ignored}` payload round-trips. Plus the
//! Demo rules (G15) and generator checks.
#![allow(clippy::too_many_lines, clippy::similar_names)]

mod common;

use common::{
    Lists, all_ids, binary, correct_payload, is_stack, is_widget, lists_of, parse, read, send,
    without_stack_selection, xml,
};
use plist::Value;
use proptest::prelude::*;
use tidy_sim::fixture::{self, demo, demo_device, demo_session, synth};
use tidy_sim::{Faults, Quirks, SetOutcome, SimDevice};

/// Same as `a` once the one thing iOS 27 resets (the chosen stack element, P14) is ignored.
fn same_read(quirks: &Quirks, a: &Lists, b: &Lists) -> bool {
    if quirks.stack_selection_dropped {
        without_stack_selection(a) == without_stack_selection(b)
    } else {
        a == b
    }
}

fn round_trips(name: &str, quirks: &Quirks) {
    // Cover both framings of the same payload: XML request and bare binary state.
    for as_binary in [false, true] {
        let mut d = SimDevice::new(demo(), quirks.clone());
        fixture::add_app_predictions_if(d.state_mut(), quirks);
        let before = read(&mut d);
        let payload = correct_payload(&mut d);
        let r = if as_binary {
            d.set_icon_state(&binary(&Value::Dictionary(payload)))
        } else {
            send(&mut d, &payload)
        };
        assert!(matches!(r.outcome, SetOutcome::Applied(_)), "{name}");
        let after = read(&mut d);
        assert!(
            same_read(quirks, &before, &after),
            "{name} (binary: {as_binary}): the read changed"
        );
        assert_eq!(all_ids(&before), all_ids(&after), "{name}");
        // Every kind of item came back as it was: widgets, stack, web clip, offloaded icon, folders.
        assert!(after.iter().flatten().any(is_stack), "{name}");
        assert!(
            after.iter().flatten().any(|i| i.contains_key("webClipURL")),
            "{name}"
        );
    }
}

#[test]
fn ios26_6_round_trips_a_correct_dict_payload() {
    round_trips("ios26_6", &Quirks::ios26_6());
}

#[test]
fn ios27_0_round_trips_a_correct_dict_payload() {
    round_trips("ios27_0", &Quirks::ios27_0());
}

#[test]
fn ios27_2_round_trips_a_correct_dict_payload() {
    round_trips("ios27_2", &Quirks::ios27_2());
}

#[test]
fn ideal_round_trips_a_correct_dict_payload() {
    round_trips("ideal", &Quirks::ideal());
}

#[test]
fn a_framed_payload_is_accepted() {
    let mut d = SimDevice::new(demo(), Quirks::ios27_2());
    let p = correct_payload(&mut d);
    let body = xml(&Value::Dictionary(p));
    let mut framed = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
    framed.extend(body);
    assert!(matches!(
        d.set_icon_state(&framed).outcome,
        SetOutcome::Applied(_)
    ));
}

#[test]
fn garbage_and_wrong_shapes_are_rejected_and_change_nothing() {
    let mut d = SimDevice::new(demo(), Quirks::ios27_2());
    let before = d.state().clone();
    for bytes in [
        b"not a plist".to_vec(),
        xml(&Value::String("x".into())),
        xml(&Value::Dictionary(plist::Dictionary::new())),
    ] {
        assert!(matches!(
            d.set_icon_state(&bytes).outcome,
            SetOutcome::Rejected(_)
        ));
    }
    assert_eq!(d.state(), &before);
}

#[test]
fn fractional_dates_can_be_rejected_as_an_experiment() {
    let mut q = Quirks::ios27_2();
    q.reject_fractional_dates = true;
    let mut d = SimDevice::new(demo(), q);
    let before = d.state().clone();
    let p = correct_payload(&mut d); // the dates in a read carry fractions
    let r = send(&mut d, &p);
    assert!(matches!(
        r.outcome,
        SetOutcome::Rejected(tidy_sim::Reject::FractionalDate)
    ));
    assert_eq!(d.state(), &before);
}

#[test]
fn a_read_carries_fractional_dates_and_every_value_type() {
    let mut d = SimDevice::new(synth(7, 4, 2, 3), Quirks::ios27_2());
    let bytes = d.get_icon_state();
    assert!(bytes.starts_with(b"bplist00"), "a binary plist");
    let text = format!("{:?}", parse(&bytes));
    assert!(text.contains("Date("), "dates survive");
    let lists = lists_of(&bytes);
    let fractional = lists.iter().flatten().any(|i| {
        i.get("iconModDate")
            .and_then(Value::as_date)
            .is_some_and(|d| d.to_xml_format().contains('.'))
    });
    assert!(fractional, "at least one date has fractional seconds");
}

// ---- Demo (G15) -----------------------------------------------------------------------------

#[test]
fn demo_is_deterministic_and_has_no_faults() {
    let (a, b) = (demo_device(), demo_device());
    assert_eq!(a.state(), b.state());
    assert_eq!(a.quirks(), &Quirks::ios27_2());
    assert_eq!(a.udid(), "00000000-0000000000000000");
    let (mut a, mut b) = (a, b);
    assert_eq!(
        a.get_icon_state(),
        b.get_icon_state(),
        "same bytes, run after run"
    );

    let mut s = demo_session();
    assert_eq!(*s.faults_mut(), Faults::none());
    assert_eq!(s.events().len(), 0);
}

#[test]
fn demo_shows_the_hazards_it_exists_to_show() {
    let d = demo_device();
    let s = d.state();
    assert!(s.pages.iter().any(|p| p.has_gap(4)), "a gap");
    assert!(s.all_icons().iter().any(|i| i.is_widget()), "widgets");
    assert!(s.web_items.len() >= 2, "a web clip and a web app");
    assert!(s.apps.values().any(|a| a.offloaded) && s.apps.values().any(|a| a.placeholder));
    assert!(s.apps.values().any(|a| a.helper));
    assert!(!s.library().is_empty(), "an App Library");
    assert!(
        s.all_icons()
            .iter()
            .any(|i| i.raw.contains_key("elementType") && i.is_widget() && is_widget(&i.raw))
    );
}

#[test]
fn demo_uses_only_synthetic_identifiers() {
    let s = demo();
    assert_eq!(s.udid, "00000000-0000000000000000");
    for id in s.apps.keys() {
        assert!(id.starts_with("app.tidy."), "{id}");
    }
    for id in s.web_items.keys() {
        assert!(
            id.starts_with("A1B2C3D4") || id.starts_with("6F1C0000"),
            "{id}"
        );
    }
}

// ---- generators -----------------------------------------------------------------------------

#[test]
fn synth_is_deterministic_and_seed_sensitive() {
    assert_eq!(synth(1, 4, 2, 2), synth(1, 4, 2, 2));
    assert_ne!(synth(1, 4, 2, 2), synth(2, 4, 2, 2));
    let s = synth(9, 5, 2, 2);
    assert_eq!(s.pages.len(), 5);
    assert_eq!(s.dock.len(), 4);
    assert_eq!(s.udid, "00000000-0000000000000000");
}

/// Page by page: the non-widget items keep their order and the widgets are the same (spec section 8.1
/// reflow tolerance). Everything else must be equal.
fn equal_up_to_reflow(a: &Lists, b: &Lists) -> bool {
    if a.len() != b.len() || a[0] != b[0] {
        return false;
    }
    a[1..].iter().zip(&b[1..]).all(|(pa, pb)| {
        let plain = |p: &Vec<plist::Dictionary>| {
            p.iter()
                .filter(|i| !is_widget(i))
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut wa: Vec<_> = pa
            .iter()
            .filter(|i| is_widget(i))
            .map(|w| format!("{w:?}"))
            .collect();
        let mut wb: Vec<_> = pb
            .iter()
            .filter(|i| is_widget(i))
            .map(|w| format!("{w:?}"))
            .collect();
        wa.sort();
        wb.sort();
        plain(pa) == plain(pb) && wa == wb
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// O§13 invariant 8, on the sim's side: a correct write of any generated phone reads back the same, up
    /// to the widget reflow and the stack reset that the profile is allowed to do.
    #[test]
    fn correct_write_round_trips_on_every_profile(
        profile in 0..4usize,
        dev in (any::<u64>(), 0..=6usize, 0..=3usize, 0..=3usize),
    ) {
        let (name, quirks) = Quirks::profiles()[profile].clone();
        let (seed, pages, folders, widgets) = dev;
        let mut state = synth(seed, pages, folders, widgets);
        fixture::add_app_predictions_if(&mut state, &quirks);
        let mut d = SimDevice::new(state, quirks.clone());
        let before = read(&mut d);
        let p = correct_payload(&mut d);
        let r = send(&mut d, &p);
        prop_assert!(matches!(r.outcome, SetOutcome::Applied(_)), "{}", name);
        let after = read(&mut d);
        let (a, b) = (without_stack_selection(&before), without_stack_selection(&after));
        prop_assert!(equal_up_to_reflow(&a, &b), "{name} seed {seed}");
    }

    #[test]
    fn arb_devices_and_inventories_are_consistent(
        dev in tidy_sim::arb::arb_device(Quirks::ios27_2()),
        inv in tidy_sim::arb::arb_inventory(),
    ) {
        let mut dev = dev;
        let raw = parse(&dev.get_icon_state());
        prop_assert!(raw.as_array().is_some_and(|a| !a.is_empty()));
        let ids: std::collections::BTreeSet<_> = inv.iter().map(|a| a.bundle.clone()).collect();
        prop_assert_eq!(ids.len(), inv.len(), "ids are unique");
    }
}

#[test]
fn arb_raw_state_yields_a_list() {
    use proptest::strategy::{Strategy, ValueTree};
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let v = tidy_sim::arb::arb_raw_state(Quirks::ios26_6())
        .new_tree(&mut runner)
        .unwrap()
        .current();
    assert!(v.as_array().is_some());
}
