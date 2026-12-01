//! Review round 5: no two inputs that differ in string content or date value parse to equal
//! values. Replies are binary only; protocol messages may be XML, without CDATA or loose dates.
//!
//! The RNG seed is fixed, so every OS explores the same cases; set `PROPTEST_RNG_SEED` to explore
//! others.

mod common;

use std::fmt::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use plist::Value;
use proptest::prelude::*;
use tidy_core::{RawError, RawMessage, RawReply};

use common::dates::{date_round_trips, system_time_tick};
use common::env::fixed_config;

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
    #![proptest_config(fixed_config(512, 0x0072_a3e5))]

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
        let mut nanos = 0i128;
        for (i, digit) in frac.iter().enumerate().take(9) {
            nanos += i128::from(*digit) * 10i128.pow(8 - u32::try_from(i).unwrap());
        }
        // A fraction `SystemTime` cannot keep (100 ns ticks on Windows) is refused too.
        if s >= 60 || frac.len() > 9 || nanos % i128::from(system_time_tick()) != 0 {
            prop_assert_eq!(got.map(|_| ()), Err(RawError::XmlDate), "{}", txt);
            return Ok(());
        }
        let off = if zulu { 0 } else { off };
        let secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s - off * 60;
        let want = at_nanos(i128::from(secs) * 1_000_000_000 + nanos);
        let Some(want) = want else { return Ok(()); };
        let got = got.unwrap();
        prop_assert_eq!(date_of(got.value()), want, "{}", txt);
    }
}

// ---- the accepted XML grammar ------------------------------------------------------------------

/// A plist value as its decoded contents: what a document of the accepted grammar says.
#[derive(Clone, Debug)]
enum Node {
    Str(String),
    Int(i128),
    Real(f64),
    /// Nanoseconds from the Unix epoch.
    Date(i128),
    Bool(bool),
    Data(Vec<u8>),
    Array(Vec<Node>),
    Dict(Vec<(String, Node)>),
}

/// A strict key of a value: reals by bit pattern, dates to the nanosecond, dictionaries in order.
fn strict(v: &Value) -> String {
    match v {
        Value::Real(x) => format!("r{:016x}", x.to_bits()),
        Value::Date(d) => {
            let t = SystemTime::from(*d);
            let n = match t.duration_since(UNIX_EPOCH) {
                Ok(d) => d.as_nanos().cast_signed(),
                Err(e) => -e.duration().as_nanos().cast_signed(),
            };
            format!("t{n}")
        }
        Value::Array(a) => format!("[{}]", a.iter().map(strict).collect::<Vec<_>>().join(",")),
        Value::Dictionary(d) => format!(
            "{{{}}}",
            d.iter()
                .map(|(k, x)| format!("{k:?}:{}", strict(x)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        other => format!("{other:?}"),
    }
}

/// The value a node stands for.
fn value_of(n: &Node) -> Value {
    match n {
        Node::Str(s) => Value::String(s.clone()),
        Node::Int(i) => Value::Integer(match i64::try_from(*i) {
            Ok(i) => i.into(),
            Err(_) => u64::try_from(*i).unwrap().into(),
        }),
        Node::Real(x) => Value::Real(*x),
        Node::Date(n) => Value::Date(at_nanos(*n).unwrap().into()),
        Node::Bool(b) => Value::Boolean(*b),
        Node::Data(d) => Value::Data(d.clone()),
        Node::Array(a) => Value::Array(a.iter().map(value_of).collect()),
        Node::Dict(d) => {
            let mut out = plist::Dictionary::new();
            for (k, x) in d {
                out.insert(k.clone(), value_of(x));
            }
            Value::Dictionary(out)
        }
    }
}

/// Choices for one encoding, from a seed.
struct Pick(u64);

impl Pick {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }

    /// XML whitespace between elements.
    fn space(&mut self) -> &'static str {
        ["", "", "\n", "\t", " ", "\r\n\t"][usize::try_from(self.below(6)).unwrap()]
    }
}

/// `s` as the text of a `string` or `key`: each character literal, as a predefined entity or as
/// a character reference.
fn encode_text(s: &str, p: &mut Pick) -> String {
    let mut out = String::new();
    for c in s.chars() {
        let entity = match c {
            '<' => Some("&lt;"),
            '>' => Some("&gt;"),
            '&' => Some("&amp;"),
            '"' => Some("&quot;"),
            '\'' => Some("&apos;"),
            _ => None,
        };
        match (p.below(4), entity) {
            (0, Some(e)) => out.push_str(e),
            (1, _) => write!(out, "&#{};", u32::from(c)).unwrap(),
            (2, _) => write!(out, "&#x{:X};", u32::from(c)).unwrap(),
            (_, Some(e)) if c == '<' || c == '&' => out.push_str(e),
            _ => out.push(c),
        }
    }
    out
}

/// `y-m-d` of `days` from 1970-01-01 (proleptic Gregorian).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn encode_date(nanos: i128, p: &mut Pick) -> String {
    let secs = i64::try_from(nanos.div_euclid(1_000_000_000)).unwrap();
    let frac = nanos.rem_euclid(1_000_000_000);
    // An offset of whole minutes, or `Z`.
    let off = if p.below(2) == 0 {
        0
    } else {
        i64::try_from(p.below(28 * 60 + 1)).unwrap() - 14 * 60
    };
    let local = secs + off * 60;
    let (year, month, day) = civil_from_days(local.div_euclid(86_400));
    let clock = local.rem_euclid(86_400);
    let mut digits = format!("{frac:09}");
    let keep = digits.trim_end_matches('0').len();
    digits.truncate(keep + usize::try_from(p.below(u64::try_from(10 - keep).unwrap())).unwrap());
    let dot = if digits.is_empty() {
        String::new()
    } else {
        format!(".{digits}")
    };
    let zone = if off == 0 && p.below(2) == 0 {
        "Z".to_owned()
    } else {
        let sign = if off < 0 { '-' } else { '+' };
        format!("{sign}{:02}:{:02}", off.abs() / 60, off.abs() % 60)
    };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{dot}{zone}",
        clock / 3600,
        clock / 60 % 60,
        clock % 60
    )
}

fn base64(data: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                char::from(A[usize::try_from(n >> (18 - 6 * i) & 63).unwrap()])
            } else {
                '='
            });
        }
    }
    out
}

/// One document of the accepted grammar for `n`.
fn encode(n: &Node, p: &mut Pick) -> String {
    fn value(n: &Node, p: &mut Pick, out: &mut String) {
        let element = |out: &mut String, name: &str, text: &str, p: &mut Pick| {
            if text.is_empty() && p.below(2) == 0 {
                write!(out, "<{name}/>").unwrap();
            } else {
                write!(out, "<{name}>{text}</{name}>").unwrap();
            }
        };
        match n {
            Node::Str(s) => element(out, "string", &encode_text(s, p), p),
            Node::Int(i) => {
                let zeros = "0".repeat(usize::try_from(p.below(3)).unwrap());
                let text = if *i < 0 {
                    format!("-{zeros}{}", -i)
                } else {
                    format!("{zeros}{i}")
                };
                element(out, "integer", &text, p);
            }
            Node::Real(x) => {
                let text = match p.below(3) {
                    0 => format!("{x}"),
                    1 => format!("{x:e}"),
                    _ => format!("{x:E}")
                        .replacen('E', "E+", 1)
                        .replacen("E+-", "E-", 1),
                };
                element(out, "real", &text, p);
            }
            Node::Date(t) => element(out, "date", &encode_date(*t, p), p),
            Node::Bool(b) => element(out, if *b { "true" } else { "false" }, "", p),
            Node::Data(d) => element(out, "data", &base64(d), p),
            Node::Array(a) if a.is_empty() && p.below(2) == 0 => out.push_str("<array/>"),
            Node::Array(a) => {
                out.push_str("<array>");
                for x in a {
                    out.push_str(p.space());
                    value(x, p, out);
                }
                write!(out, "{}</array>", p.space()).unwrap();
            }
            Node::Dict(d) if d.is_empty() && p.below(2) == 0 => out.push_str("<dict/>"),
            Node::Dict(d) => {
                out.push_str("<dict>");
                for (k, x) in d {
                    write!(
                        out,
                        "{}<key>{}</key>{}",
                        p.space(),
                        encode_text(k, p),
                        p.space()
                    )
                    .unwrap();
                    value(x, p, out);
                }
                write!(out, "{}</dict>", p.space()).unwrap();
            }
        }
    }
    let mut out = String::new();
    if p.below(2) == 0 {
        write!(
            out,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>{}",
            p.space()
        )
        .unwrap();
    }
    if p.below(2) == 0 {
        write!(
            out,
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">{}",
            p.space()
        )
        .unwrap();
    }
    out.push_str(if p.below(2) == 0 {
        "<plist version=\"1.0\">"
    } else {
        "<plist>"
    });
    out.push_str(p.space());
    value(n, p, &mut out);
    write!(out, "{}</plist>{}", p.space(), p.space()).unwrap();
    out
}

fn xml_chars() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            Just('A'),
            Just('&'),
            Just('<'),
            Just('>'),
            Just('"'),
            Just('\''),
            Just(']'),
            Just(' '),
            Just('\n'),
            Just('é'),
            Just('\u{1F600}'),
        ],
        0..5,
    )
    .prop_map(|v| v.into_iter().collect())
}

/// Leaves from small alphabets, so two independent leaves often have equal contents.
fn leaf() -> impl Strategy<Value = Node> {
    let tick = i128::from(system_time_tick());
    prop_oneof![
        xml_chars().prop_map(Node::Str),
        prop_oneof![
            (-2i128..3),
            any::<i64>().prop_map(i128::from),
            any::<u64>().prop_map(i128::from),
        ]
        .prop_map(Node::Int),
        prop_oneof![
            prop::sample::select(vec![0.0, -0.0, 1.0, 0.1, 1e300, 5e-324, -2.5]),
            any::<f64>().prop_filter("finite", |x| x.is_finite()),
        ]
        .prop_map(Node::Real),
        // 1700 to 2200, near 2001, and a few ticks apart.
        prop_oneof![
            (-8_520_336_000i128..7_258_118_400, 0i128..1_000_000_000)
                .prop_map(|(s, n)| s * 1_000_000_000 + n),
            (978_307_200_000_000_000i128..978_307_200_000_000_400),
        ]
        .prop_map(move |n| Node::Date(n - n.rem_euclid(tick))),
        any::<bool>().prop_map(Node::Bool),
        prop::collection::vec(any::<u8>(), 0..5).prop_map(Node::Data),
    ]
}

fn node() -> impl Strategy<Value = Node> {
    leaf().prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Node::Array),
            prop::collection::vec((xml_chars(), inner), 0..4).prop_map(|kv| {
                let mut seen = std::collections::HashSet::new();
                Node::Dict(
                    kv.into_iter()
                        .filter(|(k, _)| seen.insert(k.clone()))
                        .collect(),
                )
            }),
        ]
    })
}

proptest! {
    #![proptest_config(fixed_config(512, 0x0072_a3e5))]

    /// Review round 6: every document of the accepted grammar reads as exactly the value it
    /// says. Written again by the `plist` XML writer, it reads as the same value.
    #[test]
    fn grammar_documents_read_as_their_contents_and_survive_the_writer(n in node(), seed in any::<u64>()) {
        let doc = encode(&n, &mut Pick(seed));
        let m = RawMessage::parse(Bytes::from(doc.clone()));
        prop_assert!(m.is_ok(), "{} gave {:?}", doc, m);
        let read = m.unwrap().value().clone();
        prop_assert_eq!(strict(&read), strict(&value_of(&n)), "{}", doc);
        let mut again = Vec::new();
        read.to_writer_xml(&mut again).unwrap();
        let m = RawMessage::parse(Bytes::from(again.clone()));
        prop_assert!(m.is_ok(), "{} gave {:?}", String::from_utf8_lossy(&again), m);
        prop_assert_eq!(strict(m.unwrap().value()), strict(&read));
    }

    /// Review round 6: two documents of the accepted grammar read as one value exactly when
    /// their decoded contents are equal, however each is encoded.
    #[test]
    fn grammar_documents_with_other_contents_never_read_as_one(
        (a, b) in node().prop_flat_map(|a| {
            let b = prop_oneof![Just(a.clone()), node()];
            (Just(a), b)
        }),
        seed_a in any::<u64>(),
        seed_b in any::<u64>(),
    ) {
        let read = |n: &Node, seed| {
            RawMessage::parse(Bytes::from(encode(n, &mut Pick(seed)))).map(|m| strict(m.value()))
        };
        let (ra, rb) = (read(&a, seed_a).unwrap(), read(&b, seed_b).unwrap());
        let same = strict(&value_of(&a)) == strict(&value_of(&b));
        prop_assert_eq!(ra == rb, same, "{:?} vs {:?}", a, b);
    }
}

/// `{:.k$e}` text with the trailing zeros of its mantissa cut: `1.500e0` is `1.5e0`.
fn trimmed(t: &str) -> String {
    let (m, e) = t.split_once('e').expect("an exponent form");
    let m = if m.contains('.') {
        m.trim_end_matches('0').trim_end_matches('.')
    } else {
        m
    };
    format!("{m}e{e}")
}

proptest! {
    #![proptest_config(fixed_config(2048, 0x0072_a3e5))]

    /// A real reads as the nearest `f64`, so two decimals can read as one value. A real text is
    /// accepted exactly when no decimal with fewer significant digits reads back as its `f64`,
    /// and it is the nearest decimal of its length. The oracle finds both by formatting the
    /// value at each precision, not by the shortest-form printer `RawMessage` uses.
    #[test]
    fn a_real_reads_only_in_its_shortest_form(
        x in any::<f64>().prop_filter("finite, not zero", |x| x.is_finite() && *x != 0.0),
        k in 0usize..20,
    ) {
        let t = format!("{x:.k$e}");
        let y: f64 = t.parse().unwrap();
        prop_assume!(y.is_finite() && y != 0.0);
        let t = trimmed(&t);
        let digits = t.split_once('e').unwrap().0.bytes().filter(u8::is_ascii_digit).count();
        let shorter = (0..digits - 1)
            .any(|j| format!("{y:.j$e}").parse::<f64>().unwrap().to_bits() == y.to_bits());
        let nearest = trimmed(&format!("{y:.p$e}", p = digits - 1)) == t;
        let read = RawMessage::parse(Bytes::from(format!("<plist><real>{t}</real></plist>")));
        prop_assert_eq!(read.is_ok(), !shorter && nearest, "{} gave {:?}", t, read);
        if let Ok(m) = read {
            prop_assert_eq!(m.value().as_real().map(f64::to_bits), Some(y.to_bits()));
        }
    }
}
