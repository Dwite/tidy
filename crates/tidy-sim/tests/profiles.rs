//! One positive test per profile: a correct `{buttonBar, iconLists, ignored}` payload round-trips. Plus the
//! Demo rules (G15) and generator checks.
#![allow(clippy::too_many_lines, clippy::similar_names)]

mod common;

use common::{
    Lists, all_ids, binary, correct_payload, find, is_stack, is_widget, lists_of, parse, read,
    request, send, whole_seconds, windows_ticks, without_stack_selection, xml,
};
use plist::{Date, Value};
use proptest::prelude::*;
use proptest::test_runner::Config as ProptestConfig;
use tidy_sim::fixture::{self, demo, demo_device, demo_session, synth};
use tidy_sim::{NoFaults, Quirks, Reject, SetOutcome, SimDevice, SimSession};

/// Same as `a` once the one thing iOS 27 resets (the chosen stack element, P14) is ignored.
fn same_read(quirks: &Quirks, a: &Lists, b: &Lists) -> bool {
    if quirks.stack_selection_dropped {
        without_stack_selection(a) == without_stack_selection(b)
    } else {
        a == b
    }
}

fn round_trips(name: &str, quirks: &Quirks) {
    // Cover both plist formats of the same request: XML and binary.
    for as_binary in [false, true] {
        let mut d = SimDevice::new(demo(), quirks.clone());
        fixture::add_app_predictions_if(d.state_mut(), quirks);
        let before = read(&mut d);
        let payload = correct_payload(&mut d);
        let r = if as_binary {
            d.set_icon_state(&binary(&request(Value::Dictionary(payload))))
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
fn a_framed_request_is_accepted() {
    let mut d = SimDevice::new(demo(), Quirks::ios27_2());
    let p = correct_payload(&mut d);
    let body = xml(&request(Value::Dictionary(p)));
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

/// tidy writes whole-second dates by default (`wire.date_precision`, O§2.2). Whether a real phone rejects
/// fractional ones is unverified (OQ3), so every named profile accepts them. The strict oracle
/// (`reject_fractional_dates`) holds a client to the default: a normalized write applies, an unnormalized
/// one is refused whole.
#[test]
fn the_strict_oracle_takes_whole_second_dates_and_refuses_fractions() {
    for (name, q) in Quirks::profiles() {
        assert!(
            !q.reject_fractional_dates,
            "{name}: real behaviour unverified"
        );
        let mut strict = q.clone();
        strict.reject_fractional_dates = true;

        let mut d = SimDevice::new(demo(), strict.clone());
        let before = d.state().clone();
        let p = correct_payload(&mut d);
        let r = send(&mut d, &p);
        assert_eq!(
            r.outcome,
            SetOutcome::Rejected(Reject::FractionalDate),
            "{name}: dates as read carry fractions"
        );
        assert_eq!(d.state(), &before, "{name}");

        let mut expected = Value::Array(
            read(&mut d)
                .into_iter()
                .map(|l| Value::Array(l.into_iter().map(Value::Dictionary).collect()))
                .collect(),
        );
        whole_seconds(&mut expected);
        let mut normalized = Value::Dictionary(correct_payload(&mut d));
        whole_seconds(&mut normalized);
        let r = send(&mut d, normalized.as_dictionary().unwrap());
        assert!(matches!(r.outcome, SetOutcome::Applied(_)), "{name}");
        let expected = lists_of(&binary(&expected));
        assert!(
            same_read(&strict, &expected, &read(&mut d)),
            "{name}: the write applied with whole-second dates"
        );

        let mut lenient = SimDevice::new(demo(), q.clone());
        let p = correct_payload(&mut lenient);
        assert!(
            matches!(send(&mut lenient, &p).outcome, SetOutcome::Applied(_)),
            "{name}: the profile itself accepts fractions"
        );
    }
}

/// The strict oracle reads the date the wire carries, before any `SystemTime` (100 ns ticks on Windows)
/// could drop a fraction. One date in a whole-second payload is set to whole, +50 ns and +1 ns: as the
/// XML lexeme, and as the binary f64. The binary date sits near the plist epoch (2001-01-01), where an f64
/// holds 1 ns; a 2026 date has f64 steps of about 119 ns.
#[test]
fn the_strict_oracle_checks_the_wire_date_not_the_stored_one() {
    const XML_MARK: &str = "2026-09-02T12:34:56Z";
    const BIN_MARK: &str = "2001-01-01T00:00:01Z";
    const BIN_MARK_SECS: f64 = 1.0;

    /// The marked date as sent: an XML fraction suffix, or the binary f64.
    enum Wire {
        Xml(&'static str),
        Binary(f64),
    }

    fn marked(d: &mut SimDevice, mark: &str) -> Value {
        let mut p = correct_payload(d);
        common::map_items(&mut p, |i| {
            if common::item_id(i) == "app.tidy.demo.maps" {
                i.insert(
                    "iconModDate".into(),
                    Value::Date(Date::from_xml_format(mark).unwrap()),
                );
            }
        });
        let mut p = Value::Dictionary(p);
        whole_seconds(&mut p);
        request(p)
    }

    fn xml_with(d: &mut SimDevice, fraction: &str) -> Vec<u8> {
        let text = String::from_utf8(xml(&marked(d, XML_MARK))).unwrap();
        let whole = format!("<date>{XML_MARK}</date>");
        assert_eq!(text.matches(&whole).count(), 1);
        let lexeme = XML_MARK.replace('Z', &format!("{fraction}Z"));
        text.replace(&whole, &format!("<date>{lexeme}</date>"))
            .into_bytes()
    }

    fn binary_with(d: &mut SimDevice, secs: f64) -> Vec<u8> {
        let bytes = binary(&marked(d, BIN_MARK));
        let mut whole = vec![0x33];
        whole.extend(BIN_MARK_SECS.to_be_bytes());
        let at: Vec<usize> = bytes
            .windows(whole.len())
            .enumerate()
            .filter(|(_, w)| *w == whole.as_slice())
            .map(|(i, _)| i)
            .collect();
        assert_eq!(at.len(), 1, "one binary date object holds the marker");
        let mut out = bytes;
        out[at[0] + 1..at[0] + 9].copy_from_slice(&secs.to_be_bytes());
        out
    }

    for (name, q) in Quirks::profiles() {
        let mut strict = q;
        strict.reject_fractional_dates = true;
        let cases = [
            ("xml whole", Wire::Xml(""), true),
            ("xml +50 ns", Wire::Xml(".00000005"), false),
            ("xml +1 ns", Wire::Xml(".000000001"), false),
            ("binary whole", Wire::Binary(BIN_MARK_SECS), true),
            ("binary +50 ns", Wire::Binary(BIN_MARK_SECS + 50e-9), false),
            ("binary +1 ns", Wire::Binary(BIN_MARK_SECS + 1e-9), false),
        ];
        for (case, wire, applies) in cases {
            let mut d = SimDevice::new(demo(), strict.clone());
            let before = d.state().clone();
            let bytes = match wire {
                Wire::Xml(fraction) => xml_with(&mut d, fraction),
                Wire::Binary(secs) => binary_with(&mut d, secs),
            };
            let outcome = d.set_icon_state(&bytes).outcome;
            if applies {
                assert!(
                    matches!(outcome, SetOutcome::Applied(_)),
                    "{name} {case}: {outcome:?}"
                );
            } else {
                assert_eq!(
                    outcome,
                    SetOutcome::Rejected(Reject::FractionalDate),
                    "{name} {case}"
                );
                assert_eq!(d.state(), &before, "{name} {case}");
            }
        }
    }
}

// ---- dates are the same on every platform ---------------------------------------------------

/// Windows CI: a client there holds dates in 100 ns ticks. Its XML write of a read must read back the
/// same, or every round-trip test fails on Windows only.
#[test]
fn a_client_with_100ns_dates_round_trips_on_every_profile() {
    for (name, q) in Quirks::profiles() {
        let mut d = SimDevice::new(demo(), q.clone());
        fixture::add_app_predictions_if(d.state_mut(), &q);
        let before = read(&mut d);
        let mut p = Value::Dictionary(correct_payload(&mut d));
        windows_ticks(&mut p);
        send(&mut d, p.as_dictionary().unwrap());
        assert!(same_read(&q, &before, &read(&mut d)), "{name}");
    }
}

/// The sim stores a date on the 100 ns grid whatever precision the payload carries, so macOS and Windows
/// store the same value.
#[test]
fn an_incoming_date_is_stored_on_the_100ns_grid() {
    let mut d = SimDevice::new(demo(), Quirks::ios26_6());
    let mut p = correct_payload(&mut d);
    common::map_items(&mut p, |i| {
        if common::item_id(i) == "app.tidy.demo.maps" {
            i.insert(
                "iconModDate".into(),
                Value::Date(Date::from_xml_format("2026-09-01T10:00:01.136999965Z").unwrap()),
            );
        }
    });
    send(&mut d, &p);
    let stored = d
        .state()
        .all_icons()
        .into_iter()
        .find(|i| i.id == "app.tidy.demo.maps")
        .and_then(|i| i.raw.get("iconModDate"))
        .and_then(Value::as_date)
        .unwrap();
    assert_eq!(
        stored,
        Date::from_xml_format("2026-09-01T10:00:01.1369999Z").unwrap()
    );
    assert!(find(&read(&mut d), "app.tidy.demo.maps").is_some());
}

#[test]
fn fixture_dates_are_exact_in_every_representation() {
    let mut d = SimDevice::new(synth(3, 4, 2, 2), Quirks::ios27_2());
    let mut v = parse(&d.get_icon_state());
    let as_read = v.clone();
    windows_ticks(&mut v);
    assert_eq!(v, as_read, "no date moves on a 100 ns grid");
    assert_eq!(
        binary(&v),
        d.get_icon_state(),
        "and the f64 wire value is the same"
    );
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

    // The Demo session's type has no faults (a doc test proves `faults_mut` does not exist on it).
    let s: SimSession<NoFaults> = demo_session();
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
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::with_cases(64)
    })]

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
