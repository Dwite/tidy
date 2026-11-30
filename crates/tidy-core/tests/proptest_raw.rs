//! Review round 5: no two inputs that differ in string content or date value parse to equal
//! values. Replies are binary only; protocol messages may be XML, without CDATA or loose dates.

mod common;

use std::fmt::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use plist::Value;
use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;
use tidy_core::{RawError, RawMessage, RawReply};

use common::dates::{date_round_trips, system_time_tick};

/// A binary plist whose root is one object: `marker` then `payload`.
fn one_object(marker: u8, payload: &[u8]) -> Bytes {
    let mut out = b"bplist00".to_vec();
    out.push(marker);
    out.extend_from_slice(payload);
    let table = out.len();
    out.push(8);
    out.extend_from_slice(&[0; 6]);
    out.extend_from_slice(&[1, 1]);
    out.extend_from_slice(&1u64.to_be_bytes());
    out.extend_from_slice(&0u64.to_be_bytes());
    out.extend_from_slice(&(table as u64).to_be_bytes());
    Bytes::from(out)
}

/// An ASCII-typed binary string of `raw` bytes (under 15).
fn ascii_object(raw: &[u8]) -> Bytes {
    let len = u8::try_from(raw.len()).unwrap();
    assert!(len < 15);
    one_object(0x50 | len, raw)
}

fn binary(v: &Value) -> Bytes {
    let mut out = Vec::new();
    v.to_writer_binary(&mut out).unwrap();
    Bytes::from(out)
}

fn xml_doc(body: &str) -> Bytes {
    Bytes::from(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">{body}</plist>"
    ))
}

/// One XML encoding of `s`. `how` picks escapes, numeric references or CDATA sections.
fn xml_text(s: &str, how: &[u8]) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        match (c, how.get(i).copied().unwrap_or(0) % 4) {
            ('&', 0 | 3) => out.push_str("&amp;"),
            ('<', 0 | 3) => out.push_str("&lt;"),
            ('>', 0 | 3) => out.push_str("&gt;"),
            (_, 1) => write!(out, "&#{};", u32::from(c)).unwrap(),
            (_, 2) => write!(out, "<![CDATA[{c}]]>").unwrap(),
            (c, _) => out.push(c),
        }
    }
    out
}

fn text() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            Just('A'),
            Just('B'),
            Just('&'),
            Just('<'),
            Just('>'),
            Just(']'),
            Just('é'),
            Just('\u{1F600}'),
            Just('\u{FFFD}'),
            proptest::char::range('a', 'z'),
        ],
        0..8,
    )
    .prop_map(|v| v.into_iter().collect())
}

/// Days from 1970-01-01 to `y-m-d` (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The instant `nanos` from the Unix epoch. `None` where `SystemTime` cannot hold it (Windows
/// cannot hold dates before 1601).
fn at_nanos(nanos: i128) -> Option<SystemTime> {
    let d = Duration::new(
        u64::try_from(nanos.unsigned_abs() / 1_000_000_000).ok()?,
        u32::try_from(nanos.unsigned_abs() % 1_000_000_000).ok()?,
    );
    if nanos < 0 {
        UNIX_EPOCH.checked_sub(d)
    } else {
        UNIX_EPOCH.checked_add(d)
    }
}

fn date_of(v: &Value) -> SystemTime {
    match v {
        Value::Date(d) => (*d).into(),
        other => panic!("a date, got {other:?}"),
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(512),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..ProptestConfig::default()
    })]

    /// Two strings written as binary read back as themselves, so as two values.
    #[test]
    fn binary_strings_keep_their_content(a in text(), b in text()) {
        let ra = RawReply::parse(binary(&Value::String(a.clone()))).unwrap();
        let rb = RawReply::parse(binary(&Value::String(b.clone()))).unwrap();
        prop_assert_eq!(ra.value(), &Value::String(a.clone()));
        prop_assert_eq!(ra.value() == rb.value(), a == b);
    }

    /// Raw ASCII-typed bytes: either refused or read as exactly those bytes.
    #[test]
    fn binary_string_bytes_never_collapse(a in prop::collection::vec(any::<u8>(), 0..14),
                                          b in prop::collection::vec(any::<u8>(), 0..14)) {
        let read = |raw: &[u8]| RawReply::parse(ascii_object(raw)).ok().map(|r| r.value().clone());
        if let Some(v) = read(&a) {
            prop_assert_eq!(&v, &Value::String(String::from_utf8(a.clone()).unwrap()));
        }
        if let (Some(x), Some(y)) = (read(&a), read(&b)) {
            prop_assert_eq!(x == y, a == b);
        }
    }

    /// Any two binary date encodings: if both parse, they parse to two dates unless the bits
    /// are equal.
    #[test]
    fn binary_dates_never_collapse(
        a in prop_oneof![any::<u64>(), (-1e7f64..1e7).prop_map(f64::to_bits), (6e8f64..9e8).prop_map(f64::to_bits)],
        nudge in 0u64..4,
        negate in any::<bool>(),
    ) {
        let bits_b = if negate { a ^ (1 << 63) } else { a.wrapping_add(nudge) };
        let read = |bits: u64| {
            RawReply::parse(one_object(0x33, &bits.to_be_bytes())).ok().map(|r| date_of(r.value()))
        };
        if let (Some(x), Some(y)) = (read(a), read(bits_b)) {
            prop_assert_eq!(x == y, a == bits_b);
        }
    }

    /// A date written as binary reads back to the same bytes where `SystemTime` keeps its f64
    /// seconds (always with 1 ns steps). Elsewhere it is refused as non-canonical.
    #[test]
    fn written_binary_dates_read_back(nanos in -4_000_000_000_000_000_000i128..8_000_000_000_000_000_000) {
        let Some(t) = at_nanos(nanos) else { return Ok(()); };
        let bytes = binary(&Value::Date(t.into()));
        // The root date object: marker `0x33` right after the header, then the f64.
        prop_assert_eq!(bytes[8], 0x33);
        let secs = f64::from_be_bytes(bytes[9..17].try_into().unwrap());
        if date_round_trips(secs, system_time_tick()) {
            let r = RawReply::parse(bytes.clone()).unwrap();
            let again = binary(r.value());
            prop_assert_eq!(again, bytes);
        } else {
            prop_assert_eq!(
                RawReply::parse(bytes),
                Err(RawError::NonCanonicalDate { bits: secs.to_bits() })
            );
        }
    }

    /// The parser accepts a binary date exactly when its seconds survive this platform's
    /// `SystemTime`, and refuses every other one as non-canonical.
    #[test]
    fn a_binary_date_reads_back_exactly_when_system_time_keeps_it(
        secs in prop_oneof![
            (-1e10f64..1e10),
            (6e8f64..9e8),
            (-1e3f64..1e3),
            any::<u32>().prop_map(|n| 6e8 + f64::from(n) / 128.0),
        ],
    ) {
        let parsed = RawReply::parse(one_object(0x33, &secs.to_be_bytes()));
        if date_round_trips(secs, system_time_tick()) {
            prop_assert!(parsed.is_ok());
        } else {
            prop_assert_eq!(parsed, Err(RawError::NonCanonicalDate { bits: secs.to_bits() }));
        }
    }

    /// XML strings: a reply never reads XML, and a message reads each encoding as the string
    /// it encodes, or refuses it (CDATA).
    #[test]
    fn xml_strings_keep_their_content(a in text(), how_a in prop::collection::vec(any::<u8>(), 8),
                                      b in text(), how_b in prop::collection::vec(any::<u8>(), 8)) {
        let doc = |s: &str, how: &[u8]| xml_doc(&format!("<string>{}</string>", xml_text(s, how)));
        let (da, db) = (doc(&a, &how_a), doc(&b, &how_b));
        prop_assert_eq!(RawReply::parse(da.clone()), Err(RawError::NotBinary));
        let read = |d: Bytes| match RawMessage::parse(d) {
            Ok(m) => Ok(Some(m.value().clone())),
            Err(RawError::XmlCdata) => Ok(None),
            Err(e) => Err(e),
        };
        let (ra, rb) = (read(da).unwrap(), read(db).unwrap());
        if let Some(v) = &ra {
            prop_assert_eq!(v, &Value::String(a.clone()));
        }
        if let (Some(x), Some(y)) = (ra, rb) {
            prop_assert_eq!(x == y, a == b);
        }
    }

    /// XML dates: a message reads each strict date as exactly its instant, and refuses a leap
    /// second, more than 9 fraction digits and anything outside the strict form.
    #[test]
    fn xml_dates_read_as_their_instant(
        y in 1700i64..2400, mo in 1i64..=12, d in 1i64..=28, h in 0i64..24, mi in 0i64..60,
        s in 0i64..=61, frac in prop::collection::vec(0u8..10, 0..=11), off in -14i64*60..=14*60,
        zulu in any::<bool>(),
    ) {
        let frac_txt: String = frac.iter().map(|d| char::from(b'0' + d)).collect();
        let dot = if frac.is_empty() { String::new() } else { format!(".{frac_txt}") };
        let zone = if zulu {
            "Z".to_owned()
        } else {
            let sign = if off < 0 { '-' } else { '+' };
            format!("{sign}{:02}:{:02}", off.abs() / 60, off.abs() % 60)
        };
        let txt = format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}{dot}{zone}");
        let doc = xml_doc(&format!("<date>{txt}</date>"));
        prop_assert_eq!(RawReply::parse(doc.clone()), Err(RawError::NotBinary));
        let got = RawMessage::parse(doc);
        if s >= 60 || frac.len() > 9 {
            prop_assert_eq!(got.map(|_| ()), Err(RawError::XmlDate), "{}", txt);
            return Ok(());
        }
        let off = if zulu { 0 } else { off };
        let secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s - off * 60;
        let mut nanos = 0i128;
        for (i, digit) in frac.iter().enumerate() {
            nanos += i128::from(*digit) * 10i128.pow(8 - u32::try_from(i).unwrap());
        }
        let want = at_nanos(i128::from(secs) * 1_000_000_000 + nanos);
        let Some(want) = want else { return Ok(()); };
        let got = got.unwrap();
        prop_assert_eq!(date_of(got.value()), want, "{}", txt);
    }
}
