//! `decode` never panics on arbitrary plist values or bytes, and its output keeps its invariants.

mod common;

use std::collections::HashSet;
use std::sync::Arc;

use bytes::Bytes;
use plist::{Dictionary, Value};
use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;
use tidy_core::{
    DecodeError, DecodeLimits, Grid, ItemId, Layout, PageLock, RawMessage, RawReply, Session, Tile,
};

use common::{all_ids, folders, read_layout};

const KEYS: &[&str] = &[
    "bundleIdentifier",
    "displayIdentifier",
    "displayName",
    "defaultDisplayName",
    "listType",
    "iconType",
    "elementType",
    "gridSize",
    "iconLists",
    "elements",
    "webClipURL",
    "uniqueIdentifier",
    "userSelectedElementIdentifier",
    "buttonBar",
    "error",
    "Error",
    "extra",
];

const WORDS: &[&str] = &[
    "folder",
    "custom",
    "widget",
    "app",
    "appPredictions",
    "small",
    "medium",
    "large",
    "extraLarge",
    "huge",
    "com.example.a",
    "com.example.b",
    "com.example.c",
    "",
    "x",
];

fn arb_scalar() -> impl Strategy<Value = Value> {
    prop_oneof![
        any::<bool>().prop_map(Value::Boolean),
        any::<i32>().prop_map(|i| Value::Integer(i64::from(i).into())),
        (-1.0e6f64..1.0e6).prop_map(Value::Real),
        prop::sample::select(WORDS).prop_map(|s| Value::String(s.to_string())),
        ".{0,12}".prop_map(Value::String),
        prop::collection::vec(any::<u8>(), 0..8).prop_map(Value::Data),
    ]
}

/// Any value, up to a small depth. Nothing steers it towards icon-state shapes.
fn arb_value() -> impl Strategy<Value = Value> {
    arb_scalar().prop_recursive(4, 48, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..5).prop_map(Value::Array),
            prop::collection::vec((prop::sample::select(KEYS), inner), 0..5).prop_map(|kv| {
                let mut d = Dictionary::new();
                for (k, v) in kv {
                    d.insert(k.to_string(), v);
                }
                Value::Dictionary(d)
            }),
        ]
    })
}

fn word() -> impl Strategy<Value = Value> {
    prop::sample::select(WORDS).prop_map(|s| Value::String(s.to_string()))
}

/// An item that often looks like a real one: known keys, small id pool, now and then junk.
fn arb_item(depth: u32) -> BoxedStrategy<Value> {
    let ids = prop::sample::select(vec![
        "com.example.a",
        "com.example.b",
        "com.example.c",
        "uuid-1",
        "uuid-2",
    ]);
    let leaf = (
        prop::option::of(ids.clone()),
        prop::option::of(ids),
        prop::option::of(word()),
        prop::option::of(word()),
        prop::option::of(word()),
        prop::option::of(word()),
        prop::option::of(arb_value()),
        any::<bool>(),
    )
        .prop_map(
            |(bundle, display, icon_type, element_type, grid, list_type, junk, web)| {
                let mut d = Dictionary::new();
                if let Some(b) = bundle {
                    d.insert("bundleIdentifier".into(), Value::String(b.into()));
                }
                if let Some(x) = display {
                    d.insert("displayIdentifier".into(), Value::String(x.into()));
                }
                for (k, v) in [
                    ("iconType", icon_type),
                    ("elementType", element_type),
                    ("gridSize", grid),
                    ("listType", list_type),
                    ("extra", junk),
                ] {
                    if let Some(v) = v {
                        d.insert(k.into(), v);
                    }
                }
                if web {
                    d.insert(
                        "webClipURL".into(),
                        Value::String("https://example.invalid".into()),
                    );
                }
                Value::Dictionary(d)
            },
        );
    if depth == 0 {
        return prop_oneof![8 => leaf, 1 => arb_scalar()].boxed();
    }
    let folder = (
        prop::option::of(word()),
        prop::collection::vec(prop::collection::vec(arb_item(0), 0..5), 0..3),
    )
        .prop_map(|(name, pages)| {
            let mut d = Dictionary::new();
            d.insert("listType".into(), Value::String("folder".into()));
            if let Some(n) = name {
                d.insert("displayName".into(), n);
            }
            d.insert(
                "iconLists".into(),
                Value::Array(pages.into_iter().map(Value::Array).collect()),
            );
            Value::Dictionary(d)
        });
    prop_oneof![8 => leaf, 3 => folder, 1 => arb_scalar()].boxed()
}

fn arb_state() -> impl Strategy<Value = Value> {
    let pages = prop::collection::vec(prop::collection::vec(arb_item(1), 0..10), 0..6);
    let dock = prop::collection::vec(arb_item(1), 0..6);
    prop_oneof![
        8 => (dock.clone(), pages.clone()).prop_map(|(dock, pages)| {
            let mut all = vec![Value::Array(dock)];
            all.extend(pages.into_iter().map(Value::Array));
            Value::Array(all)
        }),
        2 => (dock, pages, prop::option::of(arb_value())).prop_map(|(dock, pages, extra)| {
            let mut d = Dictionary::new();
            d.insert("buttonBar".into(), Value::Array(dock));
            d.insert("iconLists".into(), Value::Array(pages.into_iter().map(Value::Array).collect()));
            if let Some(e) = extra {
                d.insert("error".into(), e);
            }
            Value::Dictionary(d)
        }),
        2 => arb_value(),
    ]
}

fn to_reply(v: &Value, binary: bool) -> Option<RawReply> {
    let mut out = Vec::new();
    if binary {
        v.to_writer_binary(&mut out).ok()?;
    } else {
        // Replies are binary only: the XML events, written as binary.
        v.to_writer_xml(&mut out).ok()?;
        out = common::try_xml_to_binary(&out)?;
    }
    RawReply::parse(Bytes::from(out)).ok()
}

fn check_invariants(l: &Layout) {
    let ids = all_ids(l);
    let unique: HashSet<&ItemId> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "item ids must be unique: {ids:?}");

    let fk: Vec<_> = folders(l).iter().map(|f| f.key()).collect();
    assert_eq!(
        fk.iter().collect::<HashSet<_>>().len(),
        fk.len(),
        "folder keys unique"
    );
    let pk: Vec<_> = l.pages().iter().map(|p| p.key()).collect();
    assert_eq!(
        pk.iter().collect::<HashSet<_>>().len(),
        pk.len(),
        "page keys unique"
    );

    for p in l.pages() {
        let unsized_item = p
            .tiles()
            .iter()
            .any(|t| matches!(t, Tile::Opaque(o) if o.footprint().is_none()));
        if unsized_item {
            assert!(matches!(p.lock(), Some(PageLock::UnknownFootprint(_))));
        }
        for t in p.tiles() {
            if let Tile::Folder(f) = t {
                assert!(
                    f.pages().iter().all(|fp| fp.icons().count() > 0),
                    "folder pages are never empty"
                );
            }
        }
    }
}

/// Two folders with the same name and members, or two pages with the same members, cannot be
/// told apart by content. G5 gives them fresh keys on purpose, so key stability does not apply.
fn indistinguishable(l: &Layout) -> bool {
    let fs: Vec<(String, Vec<ItemId>)> = folders(l)
        .iter()
        .map(|f| {
            (
                format!("{:?}", f.name()),
                f.icons().map(|i| i.id().clone()).collect(),
            )
        })
        .collect();
    let ps: Vec<Vec<ItemId>> = l
        .pages()
        .iter()
        .map(|p| p.tiles().iter().map(Tile::id).collect())
        .collect();
    let dup = |n: usize, total: usize| n != total;
    dup(fs.iter().collect::<HashSet<_>>().len(), fs.len())
        || dup(ps.iter().collect::<HashSet<_>>().len(), ps.len())
}

fn decode_default(r: &RawReply) -> Result<Layout, DecodeError> {
    read_layout(r).map(|(l, _)| l)
}

fn reread(s: &mut Session, r: &RawReply) -> Result<Layout, DecodeError> {
    s.reread(r, Arc::new(Grid::default()))?;
    Ok(s.layout().clone())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(512),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..ProptestConfig::default()
    })]

    #[test]
    fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..400)) {
        if let Ok(r) = RawReply::parse(Bytes::from(bytes)) {
            let _ = decode_default(&r);
        }
    }

    #[test]
    fn arbitrary_bytes_with_a_plist_prefix_never_panic(tail in prop::collection::vec(any::<u8>(), 0..400)) {
        for prefix in [&b"bplist00"[..], &b"<?xml version=\"1.0\"?><plist><array>"[..]] {
            let mut b = prefix.to_vec();
            b.extend_from_slice(&tail);
            let _ = RawMessage::parse_with(Bytes::from(b.clone()), &DecodeLimits::default());
            if let Ok(r) = RawReply::parse_with(Bytes::from(b), &DecodeLimits::default()) {
                let _ = decode_default(&r);
            }
        }
    }

    #[test]
    fn arbitrary_values_never_panic_and_keep_invariants(v in arb_value(), binary in any::<bool>()) {
        if let Some(r) = to_reply(&v, binary)
            && let Ok(l) = decode_default(&r)
        {
            check_invariants(&l);
        }
    }

    #[test]
    fn icon_state_shaped_values_keep_invariants(v in arb_state(), binary in any::<bool>()) {
        if let Some(r) = to_reply(&v, binary)
            && let Ok(l) = decode_default(&r)
        {
            check_invariants(&l);
        }
    }

    #[test]
    fn decode_is_deterministic(v in arb_state()) {
        if let Some(r) = to_reply(&v, false) {
            let a = decode_default(&r);
            let b = decode_default(&r);
            prop_assert_eq!(a, b);
        }
    }

    #[test]
    fn rereading_the_same_reply_keeps_every_key_and_ptr(v in arb_state()) {
        if let Some(r) = to_reply(&v, false)
            && let Ok((mut s, _)) = Session::read(&r, Arc::new(Grid::default()), &tidy_core::Looks::new())
        {
            let first = s.layout().clone();
            let second = reread(&mut s, &r).unwrap();
            check_invariants(&second);
            if !indistinguishable(&first) {
                prop_assert_eq!(&first, &second);
                for (a, b) in first.pages().iter().zip(second.pages()) {
                    prop_assert!(Arc::ptr_eq(a, b));
                }
            }
        }
    }

    #[test]
    fn decoding_a_different_reply_against_a_previous_layout_keeps_invariants(a in arb_state(), b in arb_state()) {
        if let (Some(ra), Some(rb)) = (to_reply(&a, false), to_reply(&b, true))
            && let Ok((mut s, _)) = Session::read(&ra, Arc::new(Grid::default()), &tidy_core::Looks::new())
            && let Ok(second) = reread(&mut s, &rb)
        {
            check_invariants(&second);
        }
    }
}
