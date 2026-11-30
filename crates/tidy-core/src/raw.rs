//! The raw layer (O§2.2): the exact bytes of one reply, plus their bounded parse.
//!
//! [`RawReply::parse`] is the only way to make a reply. It reads plist events and builds the
//! value on a heap stack, so hostile nesting never grows the call stack. It stops at
//! [`DecodeLimits`] (G2). Every later walk over the value is bounded by those limits.
//!
//! A dictionary with a repeated key is an error. Keeping either value would hide the other one.

use std::io::Cursor;
use std::sync::Arc;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use plist::stream::{Event, Reader};
use plist::{Date, Dictionary, Value};

/// Bounds on one reply (G2).
///
/// The 4-byte frame length cap belongs to the device crate, which enforces it before any
/// decode. That cap bounds the total input size. `max_bytes` here is a second guard for callers
/// that hold bytes from somewhere else (a backup file, a fixture, a fuzzer).
///
/// `max_depth` and `max_nodes` bound the value we build. They do not bound memory that the
/// `plist` binary reader allocates for its own offset table before it emits the first event.
/// That allocation is bounded only by the input size.
///
/// `max_bytes` also bounds the value: the string, key and data bytes of every node, counted
/// each time the parse emits it. A binary plist can point many times at one object, so a small
/// input can expand to a large value. Every reference counts at its full size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Largest accepted input, in bytes, and largest expanded value (see above).
    pub max_bytes: usize,
    /// Deepest nesting of arrays and dictionaries. The root container is depth 1.
    pub max_depth: usize,
    /// Most plist nodes: every container, scalar and dictionary key counts as one.
    pub max_nodes: usize,
}

impl Default for DecodeLimits {
    /// Real replies are a few thousand nodes and under 10 levels deep `[inf]`. These defaults
    /// leave a wide margin and still bound work. `max_bytes` matches the O§2.2 frame cap `[inf]`.
    fn default() -> Self {
        Self {
            max_bytes: 64 * 1024 * 1024,
            max_depth: 64,
            max_nodes: 250_000,
        }
    }
}

/// Why a reply could not become a [`RawReply`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RawError {
    #[error("reply is {len} bytes, over the limit of {max}")]
    TooLarge { len: usize, max: usize },
    #[error("plist nesting is deeper than {max}")]
    TooDeep { max: usize },
    #[error("plist has more than {max} nodes")]
    TooManyNodes { max: usize },
    #[error("not a valid plist: {0}")]
    Plist(Arc<str>),
    /// The value the input expands to (shared references counted at full size) is over the limit.
    #[error("plist expands to more than {max} bytes")]
    ExpandsTooLarge { max: usize },
    /// A date outside years 0000 to 9999. An XML plist cannot hold it.
    #[error("plist has a date outside years 0000 to 9999")]
    DateOutOfRange,
}

/// 0000-01-01T00:00:00Z, in seconds before the Unix epoch.
pub(crate) const FIRST_XML_SECOND: u64 = 62_167_219_200;
/// 9999-12-31T23:59:59Z, in seconds after the Unix epoch.
pub(crate) const LAST_XML_SECOND: u64 = 253_402_300_799;

/// Whether an XML plist can hold `d`: years 0000 to 9999, as RFC 3339 writes them. `plist`
/// panics when it formats a date outside that range, so every date is checked before it is
/// formatted or sent.
pub(crate) fn date_in_xml_range(d: Date) -> bool {
    match SystemTime::from(d).duration_since(UNIX_EPOCH) {
        Ok(after) => after < Duration::from_secs(LAST_XML_SECOND + 1),
        Err(e) => e.duration() <= Duration::from_secs(FIRST_XML_SECOND),
    }
}

/// One reply: the bytes as the phone sent them, and their parse.
///
/// Backups store `bytes`, never a re-encode of `value` (P33). Two replies are equal when their
/// bytes are equal.
#[derive(Clone, Debug)]
pub struct RawReply {
    bytes: Bytes,
    value: Value,
}

impl PartialEq for RawReply {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}

impl RawReply {
    /// Parse with [`DecodeLimits::default`].
    pub fn parse(bytes: Bytes) -> Result<Self, RawError> {
        Self::parse_with(bytes, &DecodeLimits::default())
    }

    /// Parse XML, binary or ASCII plist bytes, within `limits`.
    pub fn parse_with(bytes: Bytes, limits: &DecodeLimits) -> Result<Self, RawError> {
        if bytes.len() > limits.max_bytes {
            return Err(RawError::TooLarge {
                len: bytes.len(),
                max: limits.max_bytes,
            });
        }
        let value = build_value(&bytes, limits)?;
        Ok(Self { bytes, value })
    }

    /// The exact bytes of the reply.
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    pub fn value(&self) -> &Value {
        &self.value
    }
}

/// One frame of the heap stack used while building a value.
enum Frame {
    Array(Vec<Value>),
    Dict {
        map: Dictionary,
        key: Option<String>,
    },
}

fn plist_err(e: &plist::Error) -> RawError {
    RawError::Plist(Arc::from(e.to_string()))
}

fn shape_err(msg: &str) -> RawError {
    RawError::Plist(Arc::from(msg))
}

fn build_value(bytes: &[u8], limits: &DecodeLimits) -> Result<Value, RawError> {
    let mut stack: Vec<Frame> = Vec::new();
    let mut root: Option<Value> = None;
    let mut nodes = 0usize;
    let mut expanded = 0usize;

    // Before `plist` reads a date: it panics on some (see `plistdate`).
    crate::plistdate::check(bytes)?;
    for event in Reader::new(Cursor::new(bytes)) {
        let event = event.map_err(|e| plist_err(&e))?;
        nodes += 1;
        if nodes > limits.max_nodes {
            return Err(RawError::TooManyNodes {
                max: limits.max_nodes,
            });
        }
        // A shared object is emitted once per reference, so this counts it at full size each time.
        expanded = expanded.saturating_add(match &event {
            Event::Data(d) => d.len(),
            Event::String(s) => s.len(),
            _ => 1,
        });
        if expanded > limits.max_bytes {
            return Err(RawError::ExpandsTooLarge {
                max: limits.max_bytes,
            });
        }
        let value = match event {
            Event::StartArray(_) | Event::StartDictionary(_) => {
                if stack.len() >= limits.max_depth {
                    return Err(RawError::TooDeep {
                        max: limits.max_depth,
                    });
                }
                stack.push(if matches!(event, Event::StartArray(_)) {
                    Frame::Array(Vec::new())
                } else {
                    Frame::Dict {
                        map: Dictionary::new(),
                        key: None,
                    }
                });
                continue;
            }
            Event::EndCollection => match stack.pop() {
                Some(Frame::Array(items)) => Value::Array(items),
                Some(Frame::Dict { map, key: None }) => Value::Dictionary(map),
                Some(Frame::Dict { key: Some(_), .. }) => {
                    return Err(shape_err("dictionary key without a value"));
                }
                None => return Err(shape_err("unbalanced end of collection")),
            },
            Event::Boolean(b) => Value::Boolean(b),
            Event::Data(d) => Value::Data(d.into_owned()),
            Event::Date(d) if date_in_xml_range(d) => Value::Date(d),
            Event::Date(_) => return Err(RawError::DateOutOfRange),
            Event::Integer(i) => Value::Integer(i),
            Event::Real(r) => Value::Real(r),
            Event::String(s) => Value::String(s.into_owned()),
            Event::Uid(u) => Value::Uid(u),
            _ => return Err(shape_err("unsupported plist event")),
        };
        match stack.last_mut() {
            None => {
                if root.replace(value).is_some() {
                    return Err(shape_err("more than one root value"));
                }
            }
            Some(Frame::Array(items)) => items.push(value),
            Some(Frame::Dict { map, key }) => match key.take() {
                Some(k) => {
                    if map.insert(k, value).is_some() {
                        return Err(shape_err("dictionary key appears twice"));
                    }
                }
                None => match value {
                    Value::String(k) => *key = Some(k),
                    _ => return Err(shape_err("dictionary key is not a string")),
                },
            },
        }
    }
    if !stack.is_empty() {
        return Err(shape_err("unterminated collection"));
    }
    root.ok_or_else(|| shape_err("empty plist"))
}

/// One item dictionary, immutable and shared. Key order is the read's order.
///
/// `plist::Dictionary` is backed by an `IndexMap`, so it keeps insertion order. Never call
/// `Dictionary::remove` on a copy: it is `swap_remove` and moves the last key into the gap.
/// Build a filtered copy instead (see `without_keys`).
///
/// `==` is [`RawDict::same_repr`], not `plist` equality. Every model type that holds a
/// `RawDict` derives its `==` from this, and decode reuses a previous read's `Arc` only when
/// the new read is `==` to it. So `==` must be false whenever the write path would send
/// different bytes.
#[derive(Clone, Debug)]
pub struct RawDict(Arc<Dictionary>);

impl PartialEq for RawDict {
    fn eq(&self, other: &Self) -> bool {
        self.same_repr(other)
    }
}

impl RawDict {
    pub fn new(d: Dictionary) -> Self {
        Self(Arc::new(d))
    }

    pub fn as_dictionary(&self) -> &Dictionary {
        &self.0
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }

    /// The value at `key` when it is a non-empty string.
    pub fn get_str(&self, key: &str) -> Option<&str> {
        match self.0.get(key) {
            Some(Value::String(s)) if !s.is_empty() => Some(s),
            _ => None,
        }
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    /// A copy without the listed keys. Order of the kept keys is unchanged.
    #[must_use]
    pub fn without_keys(&self, drop: &[&str]) -> Self {
        let mut out = Dictionary::new();
        for (k, v) in self.0.iter() {
            if !drop.contains(&k.as_str()) {
                out.insert(k.clone(), v.clone());
            }
        }
        Self::new(out)
    }

    /// Same representation: the write path would send the same plist for both.
    ///
    /// Stricter than `plist` equality, which ignores dictionary key order and compares reals
    /// with `f64` `==`. Here dictionaries match only with the same keys in the same order, and
    /// reals match by bit pattern: `0.0` and `-0.0` differ, a NaN matches the same NaN.
    /// Integers match by value, so `-1` and `u64::MAX` differ. Dates, data, strings, booleans and
    /// UIDs match exactly. Arrays match element by element, in order.
    pub fn same_repr(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || same_repr_dict(&self.0, &other.0)
    }
}

/// Iterative, so a deep value cannot overflow the stack. See [`RawDict::same_repr`].
fn same_repr_dict(a: &Dictionary, b: &Dictionary) -> bool {
    let mut work: Vec<(&Value, &Value)> = Vec::new();
    push_dict_pairs(a, b, &mut work) && same_repr_work(work)
}

/// [`RawDict::same_repr`] for any value: a bare string in a list, say.
pub(crate) fn same_repr_value(a: &Value, b: &Value) -> bool {
    same_repr_work(vec![(a, b)])
}

fn same_repr_work<'a>(mut work: Vec<(&'a Value, &'a Value)>) -> bool {
    while let Some(pair) = work.pop() {
        let same = match pair {
            (Value::Dictionary(x), Value::Dictionary(y)) => push_dict_pairs(x, y, &mut work),
            (Value::Array(x), Value::Array(y)) => {
                work.extend(x.iter().zip(y));
                x.len() == y.len()
            }
            (Value::Real(x), Value::Real(y)) => x.to_bits() == y.to_bits(),
            // `plist::Integer` holds an `i128`, so this is exact value equality.
            (Value::Integer(x), Value::Integer(y)) => x == y,
            (Value::Boolean(x), Value::Boolean(y)) => x == y,
            (Value::Data(x), Value::Data(y)) => x == y,
            (Value::Date(x), Value::Date(y)) => x == y,
            (Value::String(x), Value::String(y)) => x == y,
            (Value::Uid(x), Value::Uid(y)) => x == y,
            // Different variants, or a variant `RawReply::parse` never builds.
            (x, y) => x == y,
        };
        if !same {
            return false;
        }
    }
    true
}

/// Compare lengths and keys in order, and queue the value pairs.
fn push_dict_pairs<'a>(
    a: &'a Dictionary,
    b: &'a Dictionary,
    work: &mut Vec<(&'a Value, &'a Value)>,
) -> bool {
    if a.len() != b.len() {
        return false;
    }
    for ((ka, va), (kb, vb)) in a.iter().zip(b.iter()) {
        if ka != kb {
            return false;
        }
        work.push((va, vb));
    }
    true
}

impl RawDict {
    /// 128-bit FNV-1a over a canonical encoding of the dictionary.
    ///
    /// Dictionary keys are sorted, so key order does not matter. Value types matter: integer
    /// and real, string and data, and the exact date all hash differently. Stable across runs,
    /// platforms and Rust versions. Not a security hash.
    pub(crate) fn content_hash(&self) -> u128 {
        let mut h = Fnv128(Fnv128::OFFSET);
        h.dict(&self.0);
        h.0
    }
}

struct Fnv128(u128);

enum Work<'a> {
    Val(&'a Value),
    Key(&'a str),
}

impl Fnv128 {
    const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 ^= u128::from(x);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }

    fn tagged(&mut self, tag: u8, payload: &[u8]) {
        self.bytes(&[tag]);
        self.bytes(&(payload.len() as u64).to_be_bytes());
        self.bytes(payload);
    }

    /// Iterative, so a deep value cannot overflow the stack.
    fn dict(&mut self, d: &Dictionary) {
        let mut work: Vec<Work<'_>> = Vec::new();
        self.open_dict(d, &mut work);
        while let Some(w) = work.pop() {
            match w {
                Work::Key(k) => self.tagged(b'k', k.as_bytes()),
                Work::Val(Value::Dictionary(d)) => self.open_dict(d, &mut work),
                Work::Val(Value::Array(a)) => {
                    self.tagged(b'A', &(a.len() as u64).to_be_bytes());
                    work.extend(a.iter().rev().map(Work::Val));
                }
                Work::Val(Value::Boolean(b)) => self.tagged(b'b', &[u8::from(*b)]),
                Work::Val(Value::Data(d)) => self.tagged(b'd', d),
                Work::Val(Value::Date(d)) => {
                    // `to_xml_format` panics outside years 0000 to 9999. A parse never makes
                    // such a date, but `RawDict::new` takes any value.
                    if date_in_xml_range(*d) {
                        self.tagged(b't', d.to_xml_format().as_bytes());
                    } else {
                        let (sign, d) = match SystemTime::from(*d).duration_since(UNIX_EPOCH) {
                            Ok(d) => (b'+', d),
                            Err(e) => (b'-', e.duration()),
                        };
                        let mut b = vec![sign];
                        b.extend_from_slice(&d.as_secs().to_be_bytes());
                        b.extend_from_slice(&d.subsec_nanos().to_be_bytes());
                        self.tagged(b'T', &b);
                    }
                }
                Work::Val(Value::Real(r)) => self.tagged(b'r', &r.to_bits().to_be_bytes()),
                Work::Val(Value::Integer(i)) => {
                    let wide: i128 = i
                        .as_signed()
                        .map(i128::from)
                        .or_else(|| i.as_unsigned().map(i128::from))
                        .unwrap_or_default();
                    self.tagged(b'i', &wide.to_be_bytes());
                }
                Work::Val(Value::String(s)) => self.tagged(b's', s.as_bytes()),
                Work::Val(Value::Uid(u)) => self.tagged(b'u', &u.get().to_be_bytes()),
                Work::Val(_) => self.tagged(b'?', &[]),
            }
        }
    }

    fn open_dict<'a>(&mut self, d: &'a Dictionary, work: &mut Vec<Work<'a>>) {
        self.tagged(b'D', &(d.len() as u64).to_be_bytes());
        let mut entries: Vec<(&'a String, &'a Value)> = d.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in entries.into_iter().rev() {
            work.push(Work::Val(v));
            work.push(Work::Key(k));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xml(body: &str) -> Bytes {
        Bytes::from(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">{body}</plist>"
        ))
    }

    #[test]
    fn dictionary_keeps_insertion_order() {
        let r = RawReply::parse(xml(
            "<dict><key>zeta</key><integer>1</integer><key>alpha</key><integer>2</integer>\
             <key>mid</key><integer>3</integer></dict>",
        ))
        .unwrap();
        let d = r.value().as_dictionary().unwrap();
        let keys: Vec<&str> = d.keys().map(String::as_str).collect();
        assert_eq!(keys, ["zeta", "alpha", "mid"]);
    }

    #[test]
    fn dictionary_remove_reorders_keys() {
        let mut d = Dictionary::new();
        for k in ["a", "b", "c", "d"] {
            d.insert(k.to_string(), Value::Boolean(true));
        }
        d.remove("a");
        let keys: Vec<&str> = d.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["d", "b", "c"],
            "swap_remove moves the last key into the gap"
        );
    }

    #[test]
    fn without_keys_keeps_order() {
        let r = RawReply::parse(xml(
            "<dict><key>a</key><true/><key>b</key><true/><key>c</key><true/><key>d</key><true/></dict>",
        ))
        .unwrap();
        let raw = RawDict::new(r.value().as_dictionary().unwrap().clone());
        let kept = raw.without_keys(&["a"]);
        assert_eq!(kept.keys().collect::<Vec<_>>(), ["b", "c", "d"]);
    }

    #[test]
    fn depth_limit_stops_deep_xml() {
        let n = 200;
        let body = format!("{}{}", "<array>".repeat(n), "</array>".repeat(n));
        let limits = DecodeLimits {
            max_depth: 32,
            ..DecodeLimits::default()
        };
        assert_eq!(
            RawReply::parse_with(xml(&body), &limits),
            Err(RawError::TooDeep { max: 32 })
        );
    }

    #[test]
    fn depth_at_limit_is_accepted() {
        let body = format!("{}{}", "<array>".repeat(8), "</array>".repeat(8));
        let limits = DecodeLimits {
            max_depth: 8,
            ..DecodeLimits::default()
        };
        assert!(RawReply::parse_with(xml(&body), &limits).is_ok());
    }

    #[test]
    fn node_limit_stops_wide_xml() {
        let body = format!("<array>{}</array>", "<true/>".repeat(1000));
        let limits = DecodeLimits {
            max_nodes: 100,
            ..DecodeLimits::default()
        };
        assert_eq!(
            RawReply::parse_with(xml(&body), &limits),
            Err(RawError::TooManyNodes { max: 100 })
        );
    }

    #[test]
    fn byte_limit_is_checked_first() {
        let limits = DecodeLimits {
            max_bytes: 4,
            ..DecodeLimits::default()
        };
        assert!(matches!(
            RawReply::parse_with(xml("<true/>"), &limits),
            Err(RawError::TooLarge { max: 4, .. })
        ));
    }

    #[test]
    fn a_repeated_key_is_an_error() {
        let twice = "<dict><key>a</key><integer>1</integer><key>a</key><integer>2</integer></dict>";
        assert!(matches!(
            RawReply::parse(xml(twice)),
            Err(RawError::Plist(_))
        ));
        let nested = format!("<array><dict><key>x</key><true/></dict>{twice}</array>");
        assert!(matches!(
            RawReply::parse(xml(&nested)),
            Err(RawError::Plist(_))
        ));
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        assert!(RawReply::parse(Bytes::from_static(b"\x00\x01not a plist")).is_err());
        assert!(RawReply::parse(Bytes::new()).is_err());
    }

    fn dict(pairs: &[(&str, Value)]) -> Dictionary {
        let mut d = Dictionary::new();
        for (k, v) in pairs {
            d.insert((*k).to_string(), v.clone());
        }
        d
    }

    fn raw(pairs: &[(&str, Value)]) -> RawDict {
        RawDict::new(dict(pairs))
    }

    #[test]
    fn same_repr_sees_top_level_key_order() {
        let a = raw(&[("a", Value::Boolean(true)), ("b", Value::Boolean(true))]);
        let b = raw(&[("b", Value::Boolean(true)), ("a", Value::Boolean(true))]);
        assert_eq!(
            a.as_dictionary(),
            b.as_dictionary(),
            "plist equality ignores order"
        );
        assert!(!a.same_repr(&b));
        assert_ne!(a, b);
    }

    #[test]
    fn same_repr_sees_nested_key_order() {
        let inner = |swap: bool| {
            let mut kv = vec![("x", Value::from(1)), ("y", Value::from(2))];
            if swap {
                kv.reverse();
            }
            Value::Array(vec![Value::Dictionary(dict(&kv))])
        };
        let a = raw(&[("elements", inner(false))]);
        let b = raw(&[("elements", inner(true))]);
        assert!(!a.same_repr(&b));
    }

    #[test]
    fn same_repr_sees_zero_sign() {
        let a = raw(&[("r", Value::Real(0.0))]);
        let b = raw(&[("r", Value::Real(-0.0))]);
        assert_eq!(
            a.as_dictionary(),
            b.as_dictionary(),
            "f64 == ignores the sign"
        );
        assert!(!a.same_repr(&b));
    }

    #[test]
    fn same_repr_sees_integer_signedness() {
        let a = raw(&[("i", Value::from(-1i64))]);
        let b = raw(&[("i", Value::from(u64::MAX))]);
        assert!(!a.same_repr(&b));
        assert!(!a.same_repr(&raw(&[("i", Value::Real(-1.0))])));
    }

    #[test]
    fn same_repr_matches_nan_with_itself() {
        let a = raw(&[("r", Value::Real(f64::NAN))]);
        let b = raw(&[("r", Value::Real(f64::NAN))]);
        assert_ne!(
            a.as_dictionary(),
            b.as_dictionary(),
            "f64 == says NaN != NaN"
        );
        assert!(a.same_repr(&b));
        assert!(a.same_repr(&a));
        assert_eq!(a, b);
    }

    #[test]
    fn same_repr_matches_identical_and_rejects_changed_values() {
        let full = || {
            raw(&[
                ("s", Value::String("x".into())),
                ("d", Value::Data(vec![1, 2])),
                ("b", Value::Boolean(false)),
                ("a", Value::Array(vec![Value::from(1), Value::from(2)])),
            ])
        };
        assert!(full().same_repr(&full()));
        let arr = raw(&[("a", Value::Array(vec![Value::from(2), Value::from(1)]))]);
        let arr2 = raw(&[("a", Value::Array(vec![Value::from(1), Value::from(2)]))]);
        assert!(!arr.same_repr(&arr2), "array order matters");
        let short = raw(&[("a", Value::Array(vec![Value::from(1)]))]);
        assert!(!short.same_repr(&arr2), "array length matters");
        let data = raw(&[("s", Value::Data(b"x".to_vec()))]);
        let string = raw(&[("s", Value::String("x".into()))]);
        assert!(!data.same_repr(&string), "data and string differ");
    }

    #[test]
    fn same_repr_survives_deep_values() {
        let deep = || {
            let mut v = Value::Boolean(true);
            for _ in 0..100_000 {
                v = Value::Array(vec![v]);
            }
            let mut d = Dictionary::new();
            d.insert("deep".to_string(), v);
            RawDict::new(d)
        };
        let (a, b) = (deep(), deep());
        assert!(a.same_repr(&b));
        // Clone and drop recurse, so leak both instead.
        std::mem::forget(a);
        std::mem::forget(b);
    }

    #[test]
    fn replies_compare_by_bytes() {
        let a = RawReply::parse(xml("<dict><key>r</key><real>0.0</real></dict>")).unwrap();
        let b = RawReply::parse(xml("<dict><key>r</key><real>-0.0</real></dict>")).unwrap();
        assert_ne!(a, b);
        assert_eq!(a, RawReply::parse(a.bytes().clone()).unwrap());
    }

    #[test]
    fn bytes_are_kept_verbatim() {
        let b = xml("<array/>");
        let r = RawReply::parse(b.clone()).unwrap();
        assert_eq!(r.bytes(), &b);
    }
}
