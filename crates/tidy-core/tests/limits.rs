//! G2: hostile input stops at the limits, without a stack overflow or unbounded work.

mod common;

use bytes::Bytes;
use plist::Value;
use tidy_core::{DecodeLimits, RawError, RawMessage, RawReply};

/// XML text: only a [`RawMessage`] reads it.
fn xml(body: &str) -> Bytes {
    Bytes::from(common::xml_doc(body))
}

/// The same events as a binary reply.
fn bin(body: &str) -> Bytes {
    Bytes::from(common::xml_to_binary(common::xml_doc(body).as_bytes()))
}

#[test]
fn xml_nested_a_hundred_thousand_deep_stops_at_the_depth_limit() {
    let n = 100_000;
    let body = format!("{}{}", "<array>".repeat(n), "</array>".repeat(n));
    assert_eq!(RawReply::parse(xml(&body)), Err(RawError::NotBinary));
    assert_eq!(
        RawMessage::parse(xml(&body)),
        Err(RawError::TooDeep {
            max: DecodeLimits::default().max_depth
        })
    );
}

#[test]
fn binary_nested_past_the_limit_stops_at_the_depth_limit() {
    // Build 200 levels on the heap, write as binary, parse with the default limit (64).
    let mut v = Value::Array(vec![]);
    for _ in 0..200 {
        v = Value::Array(vec![v]);
    }
    let mut bin = Vec::new();
    v.to_writer_binary(&mut bin).unwrap();
    // `v` is only 200 deep, so dropping it is safe. The parser must not build it again.
    drop(v);
    assert_eq!(
        RawReply::parse(Bytes::from(bin)),
        Err(RawError::TooDeep {
            max: DecodeLimits::default().max_depth
        })
    );
}

#[test]
fn nesting_exactly_at_the_default_limit_is_accepted() {
    let n = DecodeLimits::default().max_depth;
    let body = format!("{}{}", "<array>".repeat(n), "</array>".repeat(n));
    assert!(RawReply::parse(bin(&body)).is_ok());
    assert!(RawMessage::parse(xml(&body)).is_ok());
}

#[test]
fn a_flat_array_over_the_node_limit_is_refused() {
    let limits = DecodeLimits::default();
    let body = format!(
        "<array>{}</array>",
        "<integer>1</integer>".repeat(limits.max_nodes)
    );
    let over = Err(RawError::TooManyNodes {
        max: limits.max_nodes,
    });
    assert_eq!(RawReply::parse(bin(&body)).map(|_| ()), over);
    assert_eq!(RawMessage::parse(xml(&body)).map(|_| ()), over);
}

#[test]
fn dictionary_keys_count_as_nodes() {
    let limits = DecodeLimits {
        max_nodes: 10,
        ..DecodeLimits::default()
    };
    // 1 dict + 5 keys + 5 values = 11 nodes.
    let body = format!(
        "<dict>{}</dict>",
        (0..5)
            .map(|i| format!("<key>k{i}</key><true/>"))
            .collect::<Vec<_>>()
            .concat()
    );
    assert_eq!(
        RawReply::parse_with(bin(&body), &limits),
        Err(RawError::TooManyNodes { max: 10 })
    );
    assert_eq!(
        RawMessage::parse_with(xml(&body), &limits),
        Err(RawError::TooManyNodes { max: 10 })
    );
}

#[test]
fn real_sized_reply_fits_well_inside_the_defaults() {
    // 15 pages of 24 apps, about 10 nodes each: the default node cap is 30 times larger.
    let item = "<dict><key>bundleIdentifier</key><string>com.example.a</string>\
                <key>displayIdentifier</key><string>com.example.a</string>\
                <key>displayName</key><string>A</string><key>iconModDate</key>\
                <date>2026-01-02T03:04:05Z</date></dict>";
    let page = format!("<array>{}</array>", item.repeat(24));
    let body = format!("<array><array/>{}</array>", page.repeat(15));
    assert!(RawReply::parse(bin(&body)).is_ok());
}
