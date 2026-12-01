//! `Grid::from_metrics` on random dictionaries: it never panics, and it gives a grid exactly when
//! every key is one it knows, every required key is there, and every value has its type and is in
//! range. The oracle restates the rules of the `metrics` module docs on its own; it shares no code
//! with the parser. All values are synthetic.

mod common;

use bytes::Bytes;
use plist::{Dictionary, Integer, Value};
use proptest::prelude::*;
use tidy_core::{DEVICE_MAX_PAGES, Grid, GridSource, METRICS_KEYS, RawMetrics, RawReply};

use common::env::fixed_config;

const REQUIRED: [&str; 5] = [
    "homeScreenIconColumns",
    "homeScreenIconRows",
    "homeScreenIconDockMaxCount",
    "homeScreenIconFolderColumns",
    "homeScreenIconFolderRows",
];
const SIZES: [&str; 4] = [
    "homeScreenWidth",
    "homeScreenHeight",
    "homeScreenIconWidth",
    "homeScreenIconHeight",
];

/// Key names: the known ones, near misses, and others.
fn arb_key() -> impl Strategy<Value = String> {
    prop_oneof![
        8 => prop::sample::select(METRICS_KEYS.to_vec()).prop_map(str::to_owned),
        1 => prop::sample::select(vec![
            "homeScreenIconcolumns",
            "homeScreenIconColumns ",
            "homeScreenIconRowsMax",
            "",
            "x-unknown",
        ])
        .prop_map(str::to_owned),
    ]
}

fn arb_value() -> impl Strategy<Value = Value> {
    prop_oneof![
        8 => prop_oneof![-2i64..40, Just(i64::MIN), Just(i64::MAX), 99_990i64..100_010]
            .prop_map(|n| Value::Integer(Integer::from(n))),
        1 => Just(Value::Integer(Integer::from(u64::MAX))),
        2 => prop_oneof![
            Just(f64::NAN),
            Just(f64::INFINITY),
            Just(0.0),
            Just(-0.0),
            Just(4.0),
            Just(100_000.0),
            Just(100_000.5),
            -10.0f64..1000.0,
        ]
        .prop_map(Value::Real),
        1 => Just(Value::String("4".into())),
        1 => any::<bool>().prop_map(Value::Boolean),
        1 => Just(Value::Array(vec![])),
    ]
}

/// A dictionary that is mostly the five required keys with small numbers, so valid grids come up.
fn arb_dict() -> impl Strategy<Value = Dictionary> {
    let base = prop::collection::vec(1i64..9, 5);
    let extra = prop::collection::vec((arb_key(), arb_value()), 0..5);
    let drop = prop::option::weighted(0.15, 0usize..5);
    (base, extra, drop).prop_map(|(nums, extra, drop)| {
        let mut d = Dictionary::new();
        for (i, (k, n)) in REQUIRED.iter().zip(nums).enumerate() {
            if drop != Some(i) {
                d.insert((*k).into(), Value::Integer(Integer::from(n)));
            }
        }
        for (k, v) in extra {
            d.insert(k, v);
        }
        d
    })
}

/// An integer value as one number, `None` for any other type.
fn int(v: &Value) -> Option<i128> {
    let Value::Integer(i) = v else { return None };
    i.as_signed()
        .map(i128::from)
        .or_else(|| i.as_unsigned().map(i128::from))
}

/// `(cols, rows, dock, folder slots, folder pages, max pages)` if tidy may use `d`, by the
/// documented rules.
fn oracle(d: &Dictionary) -> Option<(i128, i128, i128, i128, i128, i128)> {
    if d.keys().any(|k| !METRICS_KEYS.contains(&k.as_str())) {
        return None;
    }
    let count = |k: &str, max: i128| match d.get(k) {
        None => Some(None),
        Some(v) => int(v).filter(|n| (1..=max).contains(n)).map(Some),
    };
    let mut req = Vec::new();
    for k in REQUIRED {
        req.push(count(k, 32)??);
    }
    let pages = count("homeScreenIconMaxPages", i128::from(DEVICE_MAX_PAGES))?
        .unwrap_or(i128::from(DEVICE_MAX_PAGES));
    let folder_pages = count("homeScreenIconFolderMaxPages", 256)?.unwrap_or(256);
    for k in SIZES {
        let ok = match d.get(k) {
            None => true,
            Some(Value::Real(r)) => r.is_finite() && *r > 0.0 && *r <= 100_000.0,
            Some(v) => int(v).is_some_and(|n| (1..=100_000).contains(&n)),
        };
        if !ok {
            return None;
        }
    }
    let (cols, rows, dock, fc, fr) = (req[0], req[1], req[2], req[3], req[4]);
    (cols * rows <= 32 && fc * fr <= 32).then_some((cols, rows, dock, fc * fr, folder_pages, pages))
}

fn metrics(d: &Dictionary) -> RawMetrics {
    let mut out = Vec::new();
    Value::Dictionary(d.clone())
        .to_writer_binary(&mut out)
        .unwrap();
    RawMetrics::new(RawReply::parse(Bytes::from(out)).expect("a binary plist"))
}

proptest! {
    #![proptest_config(fixed_config(4096, 0x0006_e7c5))]

    #[test]
    fn a_grid_comes_only_from_a_reply_every_rule_allows(d in arb_dict()) {
        let got = Grid::from_metrics(&metrics(&d));
        match (oracle(&d), got) {
            (Some(want), Ok(g)) => {
                let numbers = (
                    i128::from(g.cols),
                    i128::from(g.rows),
                    i128::from(g.dock_slots),
                    i128::from(g.folder_page_slots),
                    i128::from(g.folder_max_pages),
                    i128::from(g.max_pages),
                );
                prop_assert_eq!(numbers, want);
                prop_assert!(matches!(g.source, GridSource::Metrics(_)));
            }
            (None, Err(_)) => {}
            (want, got) => prop_assert!(false, "{:?}: oracle {:?}, parser {:?}", d, want, got),
        }
    }
}

/// A reply that is not a dictionary is refused, whatever it is.
#[test]
fn a_reply_that_is_not_a_dictionary_is_refused() {
    for v in [
        Value::Array(vec![]),
        Value::Integer(Integer::from(4)),
        Value::String("x".into()),
    ] {
        let mut out = Vec::new();
        v.to_writer_binary(&mut out).unwrap();
        let m = RawMetrics::new(RawReply::parse(Bytes::from(out)).unwrap());
        assert!(Grid::from_metrics(&m).is_err());
    }
}

/// Review round 1, finding 1: a reply with keys tidy does not know is refused, and no error text
/// on the way to the user (the parser's error, then the device error a write shows) holds any part
/// of a key: an unknown key may be private. The keys are synthetic.
#[test]
fn an_unknown_key_never_reaches_an_error_text() {
    let private = ["com.example.syntheticprivate", "SyntheticPrivateName"];
    let mut d = Dictionary::new();
    for k in REQUIRED {
        d.insert(k.into(), Value::Integer(Integer::from(3)));
    }
    for k in private {
        d.insert(k.into(), Value::Integer(Integer::from(1)));
    }
    let e = Grid::from_metrics(&metrics(&d)).unwrap_err();
    let device = tidy_core::DeviceError::Metrics(e.clone());
    for text in [
        e.to_string(),
        format!("{e:?}"),
        device.to_string(),
        format!("{device:?}"),
        format!("{device:#?}"),
    ] {
        assert!(text.contains("2 unknown keys"), "{text}");
        for part in ["example", "ynthetic", "rivate"] {
            assert!(!text.contains(part), "{text}");
        }
    }
}
