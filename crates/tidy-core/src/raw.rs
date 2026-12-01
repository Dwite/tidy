//! The raw layer (O§2.2): the exact bytes of one reply, plus their bounded parse.
//!
//! [`RawReply::parse`] is the only way to make a reply. It accepts only a binary plist: a real
//! phone sends SpringBoard replies as `bplist00`. The XML reader collapses distinct values to one
//! value (it drops CDATA sections and reads a leap second as the second before it), so an XML
//! reply could read equal to a target it is not. A binary date is accepted only in the one
//! encoding `plist` writes for it, so two different dates never parse to one value. A 4-byte
//! real that is a NaN is refused: widened to 8 bytes, two NaNs read as one. The date check
//! goes f64 → `SystemTime` → f64, so it depends on the step of `SystemTime`: on Windows (100 ns
//! ticks) many real phone dates with a fraction are refused. That is a safe refusal, and tidy
//! ships for macOS only (1 ns steps).
//!
//! [`RawMessage`] is for protocol messages that are XML by protocol (lockdown, usbmuxd) or whose
//! form was never measured (Installation Proxy). It reads XML too, but only after the XML passes
//! an allowlist of the plist grammar, checked on the tokenizer's events (see [`RawMessage`]). It
//! never becomes a [`RawReply`], so decode and compare never see XML.
//!
//! Both read plist events and build the value on a heap stack, so hostile nesting never grows the
//! call stack. They stop at [`DecodeLimits`] (G2). Every later walk over the value is bounded by
//! those limits.
//!
//! A dictionary with a repeated key is an error. Keeping either value would hide the other one.

use std::fmt;
use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use plist::stream::{BinaryReader, Event, OwnedEvent, XmlReader};
use plist::{Date, Dictionary, Value};

use crate::device::Detail;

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
    /// The parser's error text can quote the input, so it is in the [`Detail`], which shows only
    /// by [`Detail::reveal`].
    #[error("not a valid plist")]
    Plist(Detail),
    /// A reply must be a binary plist (`bplist00`). XML and ASCII plists are refused.
    #[error("reply is not a binary plist")]
    NotBinary,
    /// A binary date that is not the encoding `plist` writes for the date it reads as. Two such
    /// encodings (`0.0` and `-0.0`, or two values under 1 ns apart) would read as one date.
    ///
    /// No field: the date's bytes are input bytes, and an error never prints input.
    #[error("binary plist date is not in canonical form")]
    NonCanonicalDate,
    /// A message is neither a binary plist nor UTF-8 text.
    #[error("message is neither a binary plist nor UTF-8 XML")]
    NotUtf8,
    /// An XML message holds a CDATA section. The XML reader drops its text.
    #[error("XML plist holds a CDATA section")]
    XmlCdata,
    /// An XML date outside `YYYY-MM-DDTHH:MM:SS[.f{1,9}](Z|±HH:MM)` with hours under 24 and
    /// minutes and seconds under 60, or with a fraction `SystemTime` does not keep here. The
    /// reader reads a leap second as the second before it.
    #[error("XML plist date is not in the strict form")]
    XmlDate,
    /// An XML message outside the accepted plist grammar (see [`RawMessage`]). The reader drops
    /// what it does not know (comments, processing instructions, unknown entities, a nested
    /// `<plist>`) or ignores it (namespace prefixes), so two different texts could read as one
    /// value.
    #[error("XML plist holds {0}, outside the strict plist form")]
    XmlForm(&'static str),
    /// A binary 4-byte real that is a NaN. Widened to 8 bytes, two different NaNs read as one.
    #[error("binary plist holds a 4-byte NaN")]
    FloatNan,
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
///
/// `Debug` shows the size and the shape, never a name or an id (G17).
#[derive(Clone)]
pub struct RawReply {
    bytes: Bytes,
    value: Value,
}

impl fmt::Debug for RawReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawReply")
            .field("bytes", &self.bytes.len())
            .field("value", &ValueDebug(&self.value))
            .finish()
    }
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

    /// Parse binary plist bytes, within `limits`. Anything else is [`RawError::NotBinary`].
    pub fn parse_with(bytes: Bytes, limits: &DecodeLimits) -> Result<Self, RawError> {
        check_len(&bytes, limits)?;
        if !is_binary(&bytes) {
            return Err(RawError::NotBinary);
        }
        let value = parse_binary(&bytes, limits)?;
        Ok(Self { bytes, value })
    }

    /// The exact bytes of the reply.
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    pub fn value(&self) -> &Value {
        &self.value
    }

    /// The SHA-256 of the reply's content as a readback compares it. See [`ContentDigest`].
    pub fn content_digest(&self) -> ContentDigest {
        content_digest(&self.value)
    }
}

/// The SHA-256 of a raw tree's content, under the readback equality (O§6): every key, every
/// value and the order of every list count; dictionary key order and the volatile field
/// `iconModDate` do not. Two trees equal under that rule have one digest, and two that differ
/// anywhere else have two (barring a SHA-256 collision).
///
/// The apply journal keeps the digest of the reply before a write and of the tree the write
/// must leave. After a crash, recovery reads the phone and needs one of them exactly: the
/// canonical fingerprint leaves out fields a write keeps (an app's `bundleVersion`, say), so it
/// is no evidence that the phone holds the target.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentDigest(pub(crate) [u8; 32]);

impl ContentDigest {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 64 lowercase hex digits.
    pub fn to_hex(&self) -> String {
        use std::fmt::Write;
        self.0.iter().fold(String::with_capacity(64), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
    }

    /// The value of 64 lowercase hex digits, as [`ContentDigest::to_hex`] writes it.
    pub fn from_hex(s: &str) -> Option<Self> {
        crate::journal::hex32(s).map(Self)
    }
}

impl std::fmt::Debug for ContentDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ContentDigest({})", &self.to_hex()[..16])
    }
}

/// [`ContentDigest`] of any value.
pub(crate) fn content_digest(v: &Value) -> ContentDigest {
    let mut h = ShaSink::new(false);
    h.walk(vec![Work::Val(v)]);
    ContentDigest(sha2::Digest::finalize(h.sha).into())
}

/// SHA-256 of a dictionary under [`RawDict::same_repr`]: key order counts at every depth, and
/// so does the volatile field. Two dictionaries that are `==` have one value; two that are not
/// have two (barring a SHA-256 collision). The grid digest hashes its metrics reply with this.
pub(crate) fn repr_digest(d: &RawDict) -> [u8; 32] {
    let mut h = ShaSink::new(true);
    let mut work = Vec::new();
    h.open_dict(&d.0, &mut work);
    h.walk(work);
    sha2::Digest::finalize(h.sha).into()
}

/// One protocol message: lockdown, usbmuxd or Installation Proxy. Binary or XML.
///
/// Never a layout: there is no way from a `RawMessage` to a [`RawReply`]. A binary message
/// follows the [`RawReply`] rules. An XML message must be UTF-8 and is checked, event by event of
/// the tokenizer `plist` reads with, against this grammar before `plist` reads it:
///
/// - an optional XML declaration first (`version="1.0"`, optional `encoding="UTF-8"`), then an
///   optional standard plist DOCTYPE (`-//Apple//DTD PLIST 1.0//EN`, `PropertyList-1.0.dtd`);
/// - one root `<plist>`, with no attribute but an optional `version="1.0"`, holding one value;
/// - values are unprefixed plist DTD elements without attributes: `dict` (alternating `key` and
///   value), `array`, `string`, `integer`, `real`, `date`, `data`, `true` and `false`, nested
///   validly, and never a `plist`;
/// - text only inside `key`, `string`, `integer`, `real`, `date` and `data`; between elements
///   only XML whitespace (space, tab, CR, LF);
/// - in `key` and `string` the five predefined entities and character references; no
///   reference anywhere else;
/// - `integer` is `-?[0-9]+`; `real` is `-?[0-9]+(.[0-9]+)?([eE][-+]?[0-9]+)?`, finite, and zero
///   only when written as zero; `date` is the strict form of [`RawError::XmlDate`]; `true` and
///   `false` are empty;
/// - a `real` that is not zero is the shortest decimal that reads back as its `f64` (the one
///   Rust's `{:e}` prints; leading and trailing zeros and the exponent form are free). A real
///   reads as the nearest `f64`, so `0.1` and `0.10000000000000001` would read as one value: the
///   second is refused. This also refuses the 17-digit `%.17g` form some writers use. No field
///   of a protocol message that tidy reads is a real.
///
/// Everything else is refused: CDATA ([`RawError::XmlCdata`]), comments and processing
/// instructions anywhere, prefixes, other attributes, unknown entities, another DOCTYPE
/// ([`RawError::XmlForm`]). The reader drops or ignores each of those, so two different texts
/// would read as one value.
///
/// `Debug` shows the size and the shape, never a name or an id (G17).
#[derive(Clone)]
pub struct RawMessage {
    bytes: Bytes,
    value: Value,
}

impl fmt::Debug for RawMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawMessage")
            .field("bytes", &self.bytes.len())
            .field("value", &ValueDebug(&self.value))
            .finish()
    }
}

impl PartialEq for RawMessage {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}

impl RawMessage {
    /// Parse with [`DecodeLimits::default`].
    pub fn parse(bytes: Bytes) -> Result<Self, RawError> {
        Self::parse_with(bytes, &DecodeLimits::default())
    }

    /// Parse binary or strict XML plist bytes, within `limits`.
    pub fn parse_with(bytes: Bytes, limits: &DecodeLimits) -> Result<Self, RawError> {
        check_len(&bytes, limits)?;
        let value = if is_binary(&bytes) {
            parse_binary(&bytes, limits)?
        } else {
            std::str::from_utf8(&bytes).map_err(|_| RawError::NotUtf8)?;
            check_xml(&bytes)?;
            build_value(XmlReader::new(Cursor::new(&bytes[..])), limits)?
        };
        Ok(Self { bytes, value })
    }

    /// The exact bytes of the message.
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    pub fn value(&self) -> &Value {
        &self.value
    }
}

const BINARY_MAGIC: &[u8] = b"bplist00";

fn is_binary(bytes: &[u8]) -> bool {
    bytes.starts_with(BINARY_MAGIC)
}

fn check_len(bytes: &[u8], limits: &DecodeLimits) -> Result<(), RawError> {
    if bytes.len() > limits.max_bytes {
        return Err(RawError::TooLarge {
            len: bytes.len(),
            max: limits.max_bytes,
        });
    }
    Ok(())
}

fn parse_binary(bytes: &[u8], limits: &DecodeLimits) -> Result<Value, RawError> {
    binary_dates_in_range(bytes)?;
    let value = build_value(BinaryReader::new(Cursor::new(bytes)), limits)?;
    check_binary_scalars(bytes)?;
    Ok(value)
}

/// The objects a binary plist's offset table lists, each as the bytes from its marker on.
/// `Err` when the trailer or the table does not fit the bytes.
fn binary_objects(bytes: &[u8]) -> Result<impl Iterator<Item = &[u8]>, RawError> {
    let bad = || shape_err("binary plist trailer is malformed");
    let trailer = bytes
        .len()
        .checked_sub(32)
        .and_then(|at| bytes.get(at..))
        .ok_or_else(bad)?;
    let be = |b: &[u8]| b.iter().fold(0u64, |n, &x| (n << 8) | u64::from(x));
    let offset_size = usize::from(trailer[6]);
    let objects = usize::try_from(be(&trailer[8..16])).map_err(|_| bad())?;
    let table = usize::try_from(be(&trailer[24..32])).map_err(|_| bad())?;
    if !(1..=8).contains(&offset_size) {
        return Err(bad());
    }
    let table_end = objects
        .checked_mul(offset_size)
        .and_then(|n| n.checked_add(table))
        .filter(|&end| end <= bytes.len())
        .ok_or_else(bad)?;
    Ok(bytes[table..table_end]
        .chunks_exact(offset_size)
        .map(move |entry| {
            usize::try_from(be(entry))
                .ok()
                .and_then(|at| bytes.get(at..))
                .unwrap_or_default()
        }))
}

/// Every binary date is in years 0000 to 9999 and fits a `SystemTime` here (Windows starts at
/// 1601). Run before the reader: `plist` fails such a date with an untyped error. A table that
/// does not fit the bytes is left to the reader, which refuses it.
fn binary_dates_in_range(bytes: &[u8]) -> Result<(), RawError> {
    let Ok(objects) = binary_objects(bytes) else {
        return Ok(());
    };
    for object in objects {
        if let Some((0x33, rest)) = object.split_first()
            && let Some(raw) = rest.first_chunk::<8>()
            && !f64_in_range(f64::from_be_bytes(*raw) + PLIST_EPOCH.as_secs_f64())
        {
            return Err(RawError::DateOutOfRange);
        }
    }
    Ok(())
}

/// [`FIRST_XML_SECOND`] and one past [`LAST_XML_SECOND`], as `f64`, after the Unix epoch.
const FIRST_F64: f64 = -62_167_219_200.0;
const END_F64: f64 = 253_402_300_800.0;

/// A date `before` seconds before the Unix epoch, plus a second for a fraction, fits a
/// `SystemTime` (Windows starts at 1601).
fn holds_before_epoch(before: Duration) -> bool {
    before
        .checked_add(Duration::from_secs(1))
        .and_then(|d| UNIX_EPOCH.checked_sub(d))
        .is_some()
}

/// `unix` seconds after the Unix epoch is in years 0000 to 9999 and fits a `SystemTime` here.
fn f64_in_range(unix: f64) -> bool {
    // NaN is in no range.
    (FIRST_F64..END_F64).contains(&unix)
        && (unix >= 0.0 || Duration::try_from_secs_f64(-unix).is_ok_and(holds_before_epoch))
}

/// [`f64_in_range`] for whole seconds.
fn int_in_range(unix: i64) -> bool {
    let first = i64::try_from(FIRST_XML_SECOND).map_or(i64::MIN, |s| -s);
    let last = i64::try_from(LAST_XML_SECOND).unwrap_or(i64::MAX);
    (first..=last).contains(&unix)
        && (unix >= 0 || holds_before_epoch(Duration::from_secs(unix.unsigned_abs())))
}

/// 2001-01-01T00:00:00Z, the epoch of binary plist dates, in Unix seconds.
const PLIST_EPOCH: Duration = Duration::from_hours(271_752); // 978,307,200 s

/// The seconds since the plist epoch that `plist` writes for `t`: the same arithmetic as its
/// binary writer, so a date reads back to the bits it was written with.
pub(crate) fn plist_seconds(t: SystemTime) -> f64 {
    let epoch = UNIX_EPOCH + PLIST_EPOCH;
    match t.duration_since(epoch) {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    }
}

/// Every date object of a binary plist is the encoding `plist` writes for the date it reads as,
/// and no 4-byte real is a NaN. `plist` widens a 4-byte real to 8 bytes: exact and one-to-one
/// for every other value, but the hardware quiets a NaN, so `0x7f800001` and `0x7fc00001` both
/// read as `0x7ff8000020000000`. Only a NaN is refused, so every other 4-byte real still reads.
/// An 8-byte real is read bit for bit, NaN payload included.
///
/// Run after the reader accepted the bytes, so the trailer and the offset table are sound. Every
/// object the offset table lists is checked, also one no reference reaches.
fn check_binary_scalars(bytes: &[u8]) -> Result<(), RawError> {
    let bad = || shape_err("binary plist trailer is malformed");
    for object in binary_objects(bytes)? {
        if object.first() == Some(&0x22) {
            let raw: [u8; 4] = object
                .get(1..5)
                .and_then(|b| b.try_into().ok())
                .ok_or_else(bad)?;
            if f32::from_be_bytes(raw).is_nan() {
                return Err(RawError::FloatNan);
            }
            continue;
        }
        if object.first() != Some(&0x33) {
            continue;
        }
        let raw: [u8; 8] = object
            .get(1..9)
            .and_then(|b| b.try_into().ok())
            .ok_or_else(bad)?;
        let secs = f64::from_be_bytes(raw);
        if !canonical_date(secs) {
            return Err(RawError::NonCanonicalDate);
        }
    }
    Ok(())
}

/// `secs` is what `plist` writes for the date it reads `secs` as.
fn canonical_date(secs: f64) -> bool {
    let Ok(d) = Duration::try_from_secs_f64(secs.abs()) else {
        return false;
    };
    let epoch = UNIX_EPOCH + PLIST_EPOCH;
    let t = if secs < 0.0 {
        epoch.checked_sub(d)
    } else {
        epoch.checked_add(d)
    };
    t.is_some_and(|t| plist_seconds(t).to_bits() == secs.to_bits())
}

/// The DOCTYPE of an XML plist, as Apple and `plist` write it.
const PLIST_DOCTYPE: &str = r#"plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd""#;

/// One open element of an XML plist while [`check_xml`] walks it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum XmlOpen {
    Plist {
        has_value: bool,
    },
    Dict {
        key_next: bool,
    },
    Array,
    /// `key` or `string`: text and references.
    Text,
    /// `integer`, `real`, `date` or `data`: text only.
    Plain(XmlScalar),
    /// `true` or `false`.
    Empty,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum XmlScalar {
    Integer,
    Real,
    Date,
    Data,
}

/// The element a value tag opens, or `None` for a name that is not a plist value.
fn xml_value(name: &str) -> Option<XmlOpen> {
    Some(match name {
        "dict" => XmlOpen::Dict { key_next: true },
        "array" => XmlOpen::Array,
        "string" => XmlOpen::Text,
        "integer" => XmlOpen::Plain(XmlScalar::Integer),
        "real" => XmlOpen::Plain(XmlScalar::Real),
        "date" => XmlOpen::Plain(XmlScalar::Date),
        "data" => XmlOpen::Plain(XmlScalar::Data),
        "true" | "false" => XmlOpen::Empty,
        _ => return None,
    })
}

/// Check an XML message against the grammar on [`RawMessage`], on the events of the tokenizer
/// `plist` reads with, configured as `plist` configures it.
fn check_xml(bytes: &[u8]) -> Result<(), RawError> {
    use quick_xml::events::Event as X;

    let form = |what| Err(RawError::XmlForm(what));
    let mut reader = quick_xml::Reader::from_reader(bytes);
    let config = reader.config_mut();
    config.trim_text(false);
    config.check_end_names = true;
    config.expand_empty_elements = true;

    let mut stack: Vec<XmlOpen> = Vec::new();
    let mut content = String::new();
    let (mut first, mut doctype, mut started, mut done) = (true, false, false, false);
    loop {
        let event = reader
            .read_event()
            .map_err(|e| RawError::Plist(Detail::new(e.to_string())))?;
        let at_start = std::mem::replace(&mut first, false);
        match event {
            X::Eof => return if done { Ok(()) } else { form("no closed root") },
            X::Decl(d) if at_start => {
                let decl = d.as_ref().trim();
                if !matches!(
                    decl,
                    r#"xml version="1.0""#
                        | r#"xml version="1.0" encoding="UTF-8""#
                        | r#"xml version="1.0" encoding="utf-8""#
                ) {
                    return form("an XML declaration other than version 1.0 in UTF-8");
                }
            }
            X::DocType(t) if !started && !doctype && t.as_ref().trim() == PLIST_DOCTYPE => {
                doctype = true;
            }
            X::Start(e) => {
                let open = xml_open(stack.last_mut(), &e, started)?;
                started = true;
                stack.push(open);
                content.clear();
            }
            X::End(_) => {
                match stack.pop() {
                    Some(XmlOpen::Plist { has_value: false }) => return form("an empty plist"),
                    Some(XmlOpen::Dict { key_next: false }) => {
                        return form("a key without a value");
                    }
                    Some(XmlOpen::Plain(kind)) => check_xml_scalar(kind, &content)?,
                    _ => {}
                }
                content.clear();
                done = stack.is_empty();
            }
            X::Text(t) => match stack.last() {
                Some(XmlOpen::Text | XmlOpen::Plain(_)) => content.push_str(t.as_ref()),
                Some(XmlOpen::Empty) => return form("text in true or false"),
                _ if t
                    .as_ref()
                    .bytes()
                    .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n')) => {}
                _ => return form("text outside a scalar"),
            },
            X::GeneralRef(r) => match stack.last() {
                Some(XmlOpen::Text) => content.push(xml_reference(&r)?),
                Some(XmlOpen::Plain(XmlScalar::Date)) => return Err(RawError::XmlDate),
                _ => return form("a reference outside a string"),
            },
            X::CData(_) => return Err(RawError::XmlCdata),
            X::Comment(_) => return form("a comment"),
            X::PI(_) => return form("a processing instruction"),
            X::Decl(_) => return form("a misplaced XML declaration"),
            X::DocType(_) => return form("a DOCTYPE other than the plist one"),
            X::Empty(_) => return form("an empty-element tag"),
        }
    }
}

/// What a start tag opens inside `parent` (`None` at the top level). `started`: the root was
/// opened before.
fn xml_open(
    parent: Option<&mut XmlOpen>,
    e: &quick_xml::events::BytesStart<'_>,
    started: bool,
) -> Result<XmlOpen, RawError> {
    let name = e.name();
    if name.prefix().is_some() {
        return Err(RawError::XmlForm("a prefixed element"));
    }
    let name = name.as_ref();
    for a in e.attributes().with_checks(true) {
        let a = a.map_err(|e| RawError::Plist(Detail::new(e.to_string())))?;
        if !(name == "plist" && a.key.as_ref() == "version" && a.value == "1.0") {
            return Err(RawError::XmlForm("an attribute"));
        }
    }
    let value = |v| xml_value(v).ok_or(RawError::XmlForm("an unknown element"));
    match (parent, name) {
        (None, "plist") if !started => Ok(XmlOpen::Plist { has_value: false }),
        (Some(XmlOpen::Dict { key_next }), "key") if *key_next => {
            *key_next = false;
            Ok(XmlOpen::Text)
        }
        (Some(XmlOpen::Dict { key_next }), v) if !*key_next => {
            *key_next = true;
            value(v)
        }
        (Some(XmlOpen::Plist { has_value }), v) if !*has_value => {
            *has_value = true;
            value(v)
        }
        (Some(XmlOpen::Array), v) => value(v),
        _ => Err(RawError::XmlForm("an element out of place")),
    }
}

/// The character a reference in a `key` or `string` stands for: a character reference or one of
/// the five predefined entities. The reader drops any other entity.
fn xml_reference(r: &quick_xml::events::BytesRef<'_>) -> Result<char, RawError> {
    let ch = r
        .resolve_char_ref()
        .map_err(|e| RawError::Plist(Detail::new(e.to_string())))?;
    match (ch, r.as_ref()) {
        (Some(c), _) => Ok(c),
        (None, "lt") => Ok('<'),
        (None, "gt") => Ok('>'),
        (None, "amp") => Ok('&'),
        (None, "quot") => Ok('"'),
        (None, "apos") => Ok('\''),
        (None, _) => Err(RawError::XmlForm("an unknown entity")),
    }
}

/// The text of an `integer`, `real`, `date` or `data` element, once it is closed.
fn check_xml_scalar(kind: XmlScalar, text: &str) -> Result<(), RawError> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match kind {
        XmlScalar::Integer => {
            if !digits(text.strip_prefix('-').unwrap_or(text)) {
                return Err(RawError::XmlForm("an integer outside -?[0-9]+"));
            }
        }
        XmlScalar::Real => {
            let unsigned = text.strip_prefix('-').unwrap_or(text);
            let (mantissa, exponent) = unsigned
                .split_once(['e', 'E'])
                .map_or((unsigned, None), |(m, e)| (m, Some(e)));
            let (whole, frac) = mantissa
                .split_once('.')
                .map_or((mantissa, None), |(w, f)| (w, Some(f)));
            let exponent_ok =
                exponent.is_none_or(|e| digits(e.strip_prefix(['-', '+']).unwrap_or(e)));
            let shape = digits(whole) && frac.is_none_or(digits) && exponent_ok;
            // Overflow reads as infinity and underflow as zero: distinct numbers as one.
            let value = text.parse::<f64>().ok().filter(|v| v.is_finite());
            let zero_as_written = !mantissa.bytes().any(|b| (b'1'..=b'9').contains(&b));
            if !shape || value.is_none_or(|v| (v == 0.0) != zero_as_written) {
                return Err(RawError::XmlForm("a real outside the strict form"));
            }
            // A real reads as the nearest f64, so two decimals that round to one f64 would read
            // as one value. Only the shortest decimal that reads back as its f64 is accepted.
            if let Some(v) = value
                && v != 0.0
                && decimal(whole, frac, exponent) != decimal_of_shortest(v)
            {
                return Err(RawError::XmlForm("a real not in its shortest form"));
            }
        }
        XmlScalar::Date => {
            // In range before `xml_date_kept` reads it: `plist` panics on a date whose offset
            // moves it past year 9999 in UTC.
            let unix = xml_date_seconds(text).ok_or(RawError::XmlDate)?;
            if !int_in_range(unix) {
                return Err(RawError::DateOutOfRange);
            }
            if !xml_date_kept(text) {
                return Err(RawError::XmlDate);
            }
        }
        // `plist` decodes it and refuses what is not base64.
        XmlScalar::Data => {}
    }
    Ok(())
}

/// A decimal as its significant digits, with no leading or trailing zero, and the power of ten
/// of the last digit. Takes the parts of a strict `real` (shape already checked); `None` for
/// zero. `1.50`, `15e-1` and `0.0015e3` are all `("15", -1)`.
fn decimal(whole: &str, frac: Option<&str>, exponent: Option<&str>) -> Option<(String, i64)> {
    let frac = frac.unwrap_or("");
    let mut exp = exponent.map_or(Some(0), |e| e.parse::<i64>().ok())?;
    exp = exp.checked_sub(i64::try_from(frac.len()).ok()?)?;
    let all: String = whole.chars().chain(frac.chars()).collect();
    let digits = all.trim_start_matches('0');
    let trimmed = digits.trim_end_matches('0');
    if trimmed.is_empty() {
        return None;
    }
    exp = exp.checked_add(i64::try_from(digits.len() - trimmed.len()).ok()?)?;
    Some((trimmed.to_owned(), exp))
}

/// [`decimal`] of the shortest decimal that reads back as `v` (Rust's `{:e}`, which picks the
/// nearest of the shortest). `v` is finite and not zero.
fn decimal_of_shortest(v: f64) -> Option<(String, i64)> {
    let text = format!("{:e}", v.abs());
    let (mantissa, exponent) = text.split_once('e')?;
    let (whole, frac) = mantissa
        .split_once('.')
        .map_or((mantissa, None), |(w, f)| (w, Some(f)));
    decimal(whole, frac, Some(exponent))
}

/// The fraction of a strict XML date is the one `SystemTime` keeps here (100 ns ticks on
/// Windows), so two dates under one tick apart never read as one.
fn xml_date_kept(s: &str) -> bool {
    let Ok(d) = plist::Date::from_xml_format(s) else {
        return false;
    };
    let kept = match SystemTime::from(d).duration_since(UNIX_EPOCH) {
        Ok(after) => after.subsec_nanos(),
        Err(e) => (1_000_000_000 - e.duration().subsec_nanos()) % 1_000_000_000,
    };
    let fraction = s.get(19..).and_then(|r| r.strip_prefix('.')).unwrap_or("");
    let digits: String = fraction.chars().take_while(char::is_ascii_digit).collect();
    let written = format!("{digits:0<9}").parse::<u32>().unwrap_or(u32::MAX);
    kept == written
}

/// The whole seconds after the Unix epoch (negative before it) of a date in the strict form
/// `YYYY-MM-DDTHH:MM:SS[.f{1,9}](Z|±HH:MM)`: months 1 to 12, days 1 to 31, hours under 24,
/// minutes and seconds under 60. A fraction is cut, which [`int_in_range`] allows for. `None`
/// for any other text.
fn xml_date_seconds(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    let num = |from: usize, to: usize| -> Option<i64> {
        let part = b.get(from..to)?;
        part.iter()
            .all(u8::is_ascii_digit)
            .then(|| part.iter().fold(0, |n, &d| n * 10 + i64::from(d - b'0')))
    };
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    let seps = at(4, b'-') && at(7, b'-') && at(10, b'T') && at(13, b':') && at(16, b':');
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute, second) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let fields = (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        && second < 60;
    if !seps || !fields {
        return None;
    }
    let mut end = 19;
    if at(end, b'.') {
        let digits = b[end + 1..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count();
        if !(1..=9).contains(&digits) {
            return None;
        }
        end += 1 + digits;
    }
    let offset = match b.get(end..) {
        Some(b"Z") => 0,
        Some(&[sign, _, _, b':', _, _]) if sign == b'+' || sign == b'-' => {
            let (oh, om) = (num(end + 1, end + 3)?, num(end + 4, end + 6)?);
            if oh >= 24 || om >= 60 {
                return None;
            }
            (oh * 3600 + om * 60) * if sign == b'-' { -1 } else { 1 }
        }
        _ => return None,
    };
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// Days from 1970-01-01 to a proleptic Gregorian date (H. Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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
    RawError::Plist(Detail::new(e.to_string()))
}

fn shape_err(msg: &str) -> RawError {
    RawError::Plist(Detail::new(msg))
}

fn build_value(
    events: impl Iterator<Item = Result<OwnedEvent, plist::Error>>,
    limits: &DecodeLimits,
) -> Result<Value, RawError> {
    let mut stack: Vec<Frame> = Vec::new();
    let mut root: Option<Value> = None;
    let mut nodes = 0usize;
    let mut expanded = 0usize;

    for event in events {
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
///
/// `Debug` shows no text of the phone: a key shows its length, a value its kind and size, never
/// the content (G17).
#[derive(Clone)]
pub struct RawDict(Arc<Dictionary>);

/// A dictionary key for `Debug`: its length, never its text (G17). A key at any depth may name
/// something private, whatever schema key it looks like: an installed app or a later iOS may put
/// any key anywhere.
pub(crate) struct KeyDebug<'a>(pub(crate) &'a str);

impl fmt::Debug for KeyDebug<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<key {} bytes>", self.0.len())
    }
}

/// A plist value for `Debug`: a string shows its length, a dictionary its keys as [`KeyDebug`]
/// does, and no content shows (G17).
pub(crate) struct ValueDebug<'a>(pub(crate) &'a Value);

impl fmt::Debug for ValueDebug<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Value::String(s) => write!(f, "String(<{} bytes>)", s.len()),
            Value::Data(d) => write!(f, "Data(<{} bytes>)", d.len()),
            Value::Array(a) => f.debug_list().entries(a.iter().map(ValueDebug)).finish(),
            Value::Dictionary(d) => DictDebug(d).fmt(f),
            Value::Integer(_) => f.write_str("Integer"),
            Value::Real(_) => f.write_str("Real"),
            Value::Boolean(_) => f.write_str("Boolean"),
            Value::Date(_) => f.write_str("Date"),
            Value::Uid(_) => f.write_str("Uid"),
            _ => f.write_str("Other"),
        }
    }
}

struct DictDebug<'a>(&'a Dictionary);

impl fmt::Debug for DictDebug<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.0.iter().map(|(k, v)| (KeyDebug(k), ValueDebug(v))))
            .finish()
    }
}

impl fmt::Debug for RawDict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        DictDebug(&self.0).fmt(f)
    }
}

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

    /// Same representation: the write path would send the same plist for both. See the
    /// crate-private `raw::same_repr`; every key counts.
    pub fn same_repr(&self, other: &Self) -> bool {
        same_repr_dict(&self.0, &other.0, Volatile::Counted)
    }

    /// No one changed it: [`same_repr`] with the volatile field left out at every depth.
    /// `diff` and `replay` use this.
    pub(crate) fn unchanged(&self, other: &Self) -> bool {
        same_repr_dict(&self.0, &other.0, Volatile::Skipped)
    }
}

/// Whether [`same_repr`] counts the volatile field (see [`volatile`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Volatile {
    /// Every key counts: the write path sends the same bytes for both. Model `==` and decode's
    /// reuse of an earlier read use this.
    Counted,
    /// The volatile field is left out at every depth, by key: no one but the phone changed the
    /// value. `diff` and `replay` use this.
    Skipped,
}

/// The one representation equality: whether the entries `a` and `b` are the same plists, in
/// order, with the volatile
/// field counted or not. Every check of "same bytes" or "unchanged" in decode, `diff`, `replay`
/// and `Session` comes here. Only the readback ([`same_content`]) ignores key order, on purpose.
///
/// Stricter than `plist` equality, which ignores dictionary key order and compares reals with
/// `f64` `==`. Here dictionaries match only with the same keys in the same order (the volatile
/// field left out under [`Volatile::Skipped`]), and reals match by bit pattern: `0.0` and `-0.0`
/// differ, a NaN matches the same NaN. Integers match by value, so `-1` and `u64::MAX` differ.
/// Dates, data, strings, booleans and UIDs match exactly. Two value types never match. Arrays
/// match element by element, in order.
pub(crate) fn same_repr(a: &[Value], b: &[Value], v: Volatile) -> bool {
    a.len() == b.len() && same_repr_pairs(a.iter().zip(b).collect(), v)
}

/// Whether two dictionary key orders are the same under [`Volatile::Skipped`]: the volatile field
/// left out. A folder keeps its key order apart from its dictionary.
pub(crate) fn same_key_order(a: &[String], b: &[String]) -> bool {
    let kept = |k: &&String| !volatile(k);
    a.iter().filter(kept).eq(b.iter().filter(kept))
}

/// [`same_repr`] of two dictionaries.
fn same_repr_dict(a: &Arc<Dictionary>, b: &Arc<Dictionary>, v: Volatile) -> bool {
    let mut work = Vec::new();
    Arc::ptr_eq(a, b) || (push_dict_pairs(a, b, v, &mut work) && same_repr_pairs(work, v))
}

/// Iterative, so a deep value cannot overflow the stack. See [`same_repr`].
fn same_repr_pairs<'a>(mut work: Vec<(&'a Value, &'a Value)>, v: Volatile) -> bool {
    while let Some(pair) = work.pop() {
        let same = match pair {
            (Value::Dictionary(x), Value::Dictionary(y)) => push_dict_pairs(x, y, v, &mut work),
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

/// Compare keys in order, and queue the value pairs. Under [`Volatile::Skipped`] the volatile
/// field is not there.
fn push_dict_pairs<'a>(
    a: &'a Dictionary,
    b: &'a Dictionary,
    v: Volatile,
    work: &mut Vec<(&'a Value, &'a Value)>,
) -> bool {
    let (mut xs, mut ys) = (entries(a, v), entries(b, v));
    loop {
        match (xs.next(), ys.next()) {
            (None, None) => return true,
            (Some((ka, va)), Some((kb, vb))) if ka == kb => work.push((va, vb)),
            _ => return false,
        }
    }
}

impl RawDict {
    /// 128-bit FNV-1a over a canonical encoding of the dictionary: the identity of an item with
    /// no usable display id, and the raw content a readback compares exactly (O§6).
    ///
    /// Dictionary keys are sorted, so key order does not matter. Value types matter: integer
    /// and real, string and data hash differently. `iconModDate` is left out at any depth, with
    /// a value of any type: the phone sets it on a write and may cut its fraction, and no user
    /// sees it. Every other date counts, to the nanosecond. Stable across runs, platforms and
    /// Rust versions. Not a security hash.
    pub(crate) fn content_hash(&self) -> u128 {
        let mut h = Fnv128(Fnv128::OFFSET);
        let mut work = Vec::new();
        h.open_dict(&self.0, &mut work);
        h.walk(work);
        h.0
    }
}

/// [`RawDict::content_hash`] over a list of entries, in order: the raw content of one container.
pub(crate) fn entries_hash(entries: &[Value]) -> u128 {
    let mut h = Fnv128(Fnv128::OFFSET);
    h.tagged(b'A', &(entries.len() as u64).to_be_bytes());
    h.walk(entries.iter().rev().map(Work::Val).collect());
    h.0
}

/// [`RawDict::content_hash`] of any value: dictionary keys sorted, `iconModDate` left out.
/// Equal under [`same_content`] means equal here. A bucket key, never a proof of equality.
pub(crate) fn value_hash(v: &Value) -> u128 {
    let mut h = Fnv128(Fnv128::OFFSET);
    h.walk(vec![Work::Val(v)]);
    h.0
}

/// The one field a write may change and no user sees: `iconModDate`, by key, with a value of
/// any type, at any depth. It is the only field a readback leaves out (O§6), and the only one
/// `diff` and `replay` do not count as a change ([`Volatile::Skipped`]). A real phone read showed
/// no other date field, so every other date compares exactly.
///
/// The field and all it holds are invisible to every judgement: equality, hashes, the
/// readback census, `diff`, `replay` and the transforms read a dictionary through [`visible`]
/// (or [`entries`] with [`Volatile::Skipped`]). Only the write path and "same bytes"
/// ([`Volatile::Counted`]) keep it, so the phone gets its bytes back.
pub(crate) fn volatile(key: &str) -> bool {
    key == "iconModDate"
}

/// The entries of `d` a judgement sees: every one but the volatile field (see [`volatile`]),
/// in order. Every walker over raw values reads a dictionary through this.
pub(crate) fn visible(d: &Dictionary) -> impl Iterator<Item = (&String, &Value)> {
    entries(d, Volatile::Skipped)
}

/// The entries of `d` in order: all of them under [`Volatile::Counted`], the [`visible`] ones
/// under [`Volatile::Skipped`].
fn entries(d: &Dictionary, v: Volatile) -> impl Iterator<Item = (&String, &Value)> {
    d.iter()
        .filter(move |(k, _)| v == Volatile::Counted || !volatile(k))
}

/// The readback equality (O§6): every key, every value and the order of every list must be
/// equal. Only dictionary key order and the volatile field (see [`volatile`]) do not count.
/// Key order is left out on purpose: the phone may write a dictionary back in another order.
/// Nothing that decides "same bytes" or "unchanged" uses this; see [`same_repr`].
/// Reals compare by bit pattern, integers by value, dates exactly, and two different value
/// types never match. Iterative, so a deep value cannot overflow the stack.
pub(crate) fn same_content(left: &Value, right: &Value) -> bool {
    let kept = |d: &Dictionary| visible(d).count();
    let mut work: Vec<(&Value, &Value)> = vec![(left, right)];
    while let Some(pair) = work.pop() {
        let same = match pair {
            (Value::Dictionary(da), Value::Dictionary(db)) => {
                kept(da) == kept(db)
                    && visible(da).all(|(k, va)| match db.get(k) {
                        Some(vb) => {
                            work.push((va, vb));
                            true
                        }
                        _ => false,
                    })
            }
            (Value::Array(xa), Value::Array(xb)) => {
                work.extend(xa.iter().zip(xb));
                xa.len() == xb.len()
            }
            (Value::Date(ta), Value::Date(tb)) => ta == tb,
            (Value::Real(ra), Value::Real(rb)) => ra.to_bits() == rb.to_bits(),
            (Value::Integer(ia), Value::Integer(ib)) => ia == ib,
            (Value::Boolean(ba), Value::Boolean(bb)) => ba == bb,
            (Value::Data(da), Value::Data(db)) => da == db,
            (Value::String(sa), Value::String(sb)) => sa == sb,
            (Value::Uid(ua), Value::Uid(ub)) => ua == ub,
            _ => false,
        };
        if !same {
            return false;
        }
    }
    true
}

/// Nanoseconds from the Unix epoch, negative before it. Two equal dates give one number.
fn date_nanos(t: plist::Date) -> i128 {
    let t = std::time::SystemTime::from(t);
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i128::try_from(d.as_nanos()).unwrap_or(i128::MAX),
        Err(e) => i128::try_from(e.duration().as_nanos()).map_or(i128::MIN, |n| -n),
    }
}

struct Fnv128(u128);

impl Fnv128 {
    const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
}

impl Sink for Fnv128 {
    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 ^= u128::from(x);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }
}

/// SHA-256 over the same canonical encoding: [`ContentDigest`], or with `ordered`
/// [`repr_digest`].
struct ShaSink {
    sha: sha2::Sha256,
    ordered: bool,
}

impl ShaSink {
    fn new(ordered: bool) -> Self {
        Self {
            sha: <sha2::Sha256 as sha2::Digest>::new(),
            ordered,
        }
    }
}

impl Sink for ShaSink {
    fn bytes(&mut self, b: &[u8]) {
        sha2::Digest::update(&mut self.sha, b);
    }

    fn ordered(&self) -> bool {
        self.ordered
    }
}

enum Work<'a> {
    Val(&'a Value),
    Key(&'a str),
}

/// The canonical encoding of a value that the content hashes read: tagged, length-prefixed,
/// dictionary keys sorted, the volatile field left out. Equal under [`same_content`] means the
/// same bytes here.
trait Sink {
    fn bytes(&mut self, b: &[u8]);

    /// Keep each dictionary's key order and its volatile field, as [`RawDict::same_repr`] does.
    fn ordered(&self) -> bool {
        false
    }

    fn tagged(&mut self, tag: u8, payload: &[u8]) {
        self.bytes(&[tag]);
        self.bytes(&(payload.len() as u64).to_be_bytes());
        self.bytes(payload);
    }

    /// Iterative, so a deep value cannot overflow the stack.
    fn walk(&mut self, mut work: Vec<Work<'_>>) {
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
                Work::Val(Value::Date(t)) => self.tagged(b't', &date_nanos(*t).to_be_bytes()),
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
        let ordered = self.ordered();
        let mut entries: Vec<(&'a String, &'a Value)> = if ordered {
            entries(d, Volatile::Counted).collect()
        } else {
            visible(d).collect()
        };
        self.tagged(b'D', &(entries.len() as u64).to_be_bytes());
        if !ordered {
            entries.sort_by(|a, b| a.0.cmp(b.0));
        }
        for (k, v) in entries.into_iter().rev() {
            work.push(Work::Val(v));
            work.push(Work::Key(k));
        }
    }
}

/// Test only: the same events as `xml`, written as a binary plist. Keeps key order and repeated
/// keys. Never for device bytes: it would carry the XML reader's ambiguities into a reply.
#[cfg(test)]
pub(crate) fn xml_to_binary(xml: &[u8]) -> Vec<u8> {
    use plist::stream::Writer;
    let mut out = Vec::new();
    let mut w = plist::stream::BinaryWriter::new(&mut out);
    for e in XmlReader::new(Cursor::new(xml)) {
        w.write(e.expect("test XML parses")).expect("binary write");
    }
    drop(w);
    out
}

/// Test only: a plist document around `body`, as binary.
#[cfg(test)]
pub(crate) fn xml_body_to_binary(body: &str) -> Bytes {
    Bytes::from(xml_to_binary(
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">{body}</plist>"
        )
        .as_bytes(),
    ))
}

#[cfg(test)]
#[path = "../tests/common/dates.rs"]
mod test_dates;

#[cfg(test)]
mod tests {
    use super::test_dates::{date_round_trips, system_time_tick};
    use super::*;

    fn xml_text(body: &str) -> Bytes {
        Bytes::from(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">{body}</plist>"
        ))
    }

    fn xml(body: &str) -> Bytes {
        xml_body_to_binary(body)
    }

    #[test]
    fn xml_date_seconds_reads_the_strict_form() {
        let at = xml_date_seconds;
        assert_eq!(at("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(at("2001-01-01T00:00:00Z"), Some(978_307_200));
        assert_eq!(at("2026-09-01T10:00:01.375Z"), Some(1_788_256_801));
        assert_eq!(at("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(at("0000-01-01T00:00:00Z"), Some(-62_167_219_200));
        assert_eq!(at("9999-12-31T23:59:59Z"), Some(253_402_300_799));
        for bad in [
            "",
            "2026-09-01",
            "2026-09-01T10:00:01",
            "2026-13-01T10:00:01Z",
            "2026-09-00T10:00:01Z",
            "2026-09-01T10:00:01.Z",
            "2026-09-01T10:00:01.1234567891Z",
            " 2026-09-01T10:00:01Z",
            "2026-09-01T10:00:01+0100",
            "2026-09-01t10:00:01Z",
            "2026-09-01T10:00:60Z",
        ] {
            assert_eq!(at(bad), None, "{bad}");
        }
    }

    /// Round 2 of PR 11: an offset that moves a date past year 9999 (or before year 0000) in
    /// UTC panicked inside `plist`. A typed error now, before `plist` reads the date.
    #[test]
    fn an_xml_offset_across_the_range_is_a_typed_error() {
        for (d, ok) in [
            ("9999-12-31T22:30:00-01:00", true),
            ("9999-12-31T23:30:00-01:00", false),
            ("0000-01-01T01:30:00+01:00", true),
            ("0000-01-01T00:30:00+01:00", false),
        ] {
            // Windows cannot hold year 0, so there the early dates are out of range too.
            if d.starts_with("0000")
                && UNIX_EPOCH
                    .checked_sub(Duration::from_secs(FIRST_XML_SECOND + 1))
                    .is_none()
            {
                continue;
            }
            let got = RawMessage::parse(xml_text(&format!("<date>{d}</date>")));
            if ok {
                assert!(got.is_ok(), "{d}: {got:?}");
            } else {
                assert_eq!(got.unwrap_err(), RawError::DateOutOfRange, "{d}");
            }
        }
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
    fn unchanged_skips_icon_mod_date_at_every_depth_and_nothing_else() {
        let item = |date: i64, swap: bool, extra: bool| {
            let mut kv = vec![("x", Value::from(1)), ("iconModDate", Value::from(date))];
            if extra {
                kv.push(("z", Value::from(3)));
            }
            if swap {
                kv.reverse();
            }
            let deep = Value::Dictionary(dict(&[("inner", Value::Dictionary(dict(&kv)))]));
            raw(&[
                ("iconModDate", Value::from(date)),
                ("elements", Value::Array(vec![deep])),
            ])
        };
        let a = item(1, false, false);
        assert!(a.unchanged(&item(2, false, false)));
        assert!(!a.same_repr(&item(2, false, false)));
        // `iconModDate` moves, `x` stays first among the kept keys: still unchanged.
        assert!(a.unchanged(&item(2, true, false)));
        assert!(!a.unchanged(&item(1, false, true)));
        assert!(!item(1, false, true).unchanged(&item(1, true, true)));
        // Not there at all is the same as any value.
        let bare = raw(&[("x", Value::from(1))]);
        assert!(bare.unchanged(&raw(&[
            ("iconModDate", Value::from(9)),
            ("x", Value::from(1))
        ])));
    }

    #[test]
    fn same_repr_of_entries_sees_nested_key_order_and_types() {
        let entries = |kv: &[(&str, Value)]| vec![Value::Array(vec![Value::Dictionary(dict(kv))])];
        let xy = entries(&[("x", Value::from(1)), ("y", Value::from(2))]);
        let yx = entries(&[("y", Value::from(2)), ("x", Value::from(1))]);
        let real = entries(&[("x", Value::Real(1.0)), ("y", Value::from(2))]);
        for v in [Volatile::Counted, Volatile::Skipped] {
            assert!(same_repr(&xy, &xy.clone(), v));
            assert!(!same_repr(&xy, &yx, v));
            assert!(!same_repr(&xy, &real, v));
            assert!(!same_repr(&xy, &[], v));
        }
        // `plist` equality ignores the key order.
        assert_eq!(xy, yx);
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

    #[test]
    fn content_hash_leaves_out_icon_mod_date_and_keeps_types() {
        let base = raw(&[("displayName", Value::String("x".into()))]);
        let at = |ms| {
            Value::Date(
                (std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(ms)).into(),
            )
        };
        let dated = raw(&[
            ("displayName", Value::String("x".into())),
            ("iconModDate", at(1000)),
        ]);
        assert_eq!(base.content_hash(), dated.content_hash());
        // Every other date counts, to the fraction.
        let seen = |ms| {
            raw(&[
                ("displayName", Value::String("x".into())),
                ("seenAt", at(ms)),
            ])
        };
        assert_ne!(base.content_hash(), seen(1000).content_hash());
        assert_ne!(seen(1000).content_hash(), seen(1001).content_hash());
        assert_eq!(seen(1000).content_hash(), seen(1000).content_hash());
        let seen_v = |ms| Value::Dictionary(dict(&[("seenAt", at(ms))]));
        assert!(!same_content(&seen_v(1000), &seen_v(1001)));
        assert!(same_content(&seen_v(1000), &seen_v(1000)));
        let mod_date_as_int = raw(&[
            ("iconModDate", Value::from(5)),
            ("displayName", Value::String("x".into())),
        ]);
        assert_eq!(base.content_hash(), mod_date_as_int.content_hash());
        let int = raw(&[("n", Value::from(1))]);
        let real = raw(&[("n", Value::Real(1.0))]);
        assert_ne!(int.content_hash(), real.content_hash());
    }

    /// The journal's evidence (review round 1, PR 14): one digest for trees the readback calls
    /// equal, another for any field it counts, `bundleVersion` too.
    #[test]
    fn the_content_digest_follows_the_readback_equality() {
        let app = |version: &str, mod_date: i64, first: bool| {
            let mut pairs = vec![
                ("bundleIdentifier", Value::String("com.example.a".into())),
                ("bundleVersion", Value::String(version.into())),
                ("iconModDate", Value::from(mod_date)),
            ];
            if !first {
                pairs.reverse();
            }
            Value::Array(vec![Value::Array(vec![Value::Dictionary(dict(&pairs))])])
        };
        let a = app("1", 1, true);
        for same in [app("1", 2, true), app("1", 1, false)] {
            assert!(same_content(&a, &same));
            assert_eq!(content_digest(&a), content_digest(&same));
        }
        let other = app("2", 1, true);
        assert!(!same_content(&a, &other));
        assert_ne!(content_digest(&a), content_digest(&other));
        let d = content_digest(&a);
        assert_eq!(ContentDigest::from_hex(&d.to_hex()), Some(d));
        assert_eq!(format!("{d:?}").len(), "ContentDigest()".len() + 16);
    }

    #[test]
    fn entries_hash_sees_order() {
        let a = Value::String("a".into());
        let b = Value::Dictionary(dict(&[("k", Value::from(1))]));
        assert_ne!(entries_hash(&[a.clone(), b.clone()]), entries_hash(&[b, a]));
    }

    // ---- binary only, exact dates, strict XML messages ------------------------------------

    /// A binary plist whose root is one object: `marker` then `payload`.
    fn one_object(marker: u8, payload: &[u8]) -> Bytes {
        let mut out = b"bplist00".to_vec();
        out.push(marker);
        out.extend_from_slice(payload);
        let table = out.len();
        out.push(8); // offset of object 0
        out.extend_from_slice(&[0; 6]);
        out.push(1); // offset size
        out.push(1); // reference size
        out.extend_from_slice(&1u64.to_be_bytes()); // objects
        out.extend_from_slice(&0u64.to_be_bytes()); // root
        out.extend_from_slice(&(table as u64).to_be_bytes());
        Bytes::from(out)
    }

    fn date_bits(secs: f64) -> Bytes {
        one_object(0x33, &secs.to_be_bytes())
    }

    #[test]
    fn xml_is_not_a_reply() {
        for body in ["<string>AB</string>", "<array/>", "<true/>"] {
            assert_eq!(RawReply::parse(xml_text(body)), Err(RawError::NotBinary));
        }
        assert_eq!(
            RawReply::parse(Bytes::from_static(b"(\"a\")")),
            Err(RawError::NotBinary),
            "ASCII plists are refused too"
        );
    }

    /// Review round 5: `<string>A<![CDATA[C]]>B</string>` read as `AB`.
    #[test]
    fn cdata_never_reads_as_other_text() {
        let plain = xml_text("<string>AB</string>");
        let cdata = xml_text("<string>A<![CDATA[C]]>B</string>");
        assert_eq!(RawReply::parse(cdata.clone()), Err(RawError::NotBinary));
        assert_eq!(RawMessage::parse(cdata), Err(RawError::XmlCdata));
        let m = RawMessage::parse(plain).unwrap();
        assert_eq!(m.value(), &Value::String("AB".into()));
    }

    /// Review round 5: a leap second read as the second before it.
    #[test]
    fn a_leap_second_never_reads_as_another_date() {
        // The last 100 ns tick before the leap second: kept on every platform.
        let before = xml_text("<date>2016-12-31T23:59:59.9999999Z</date>");
        let leap = xml_text("<date>2016-12-31T23:59:60Z</date>");
        assert_eq!(RawReply::parse(leap.clone()), Err(RawError::NotBinary));
        assert_eq!(RawMessage::parse(leap), Err(RawError::XmlDate));
        assert!(RawMessage::parse(before).is_ok());
        for bad in [
            "<date>2016-12-31T23:59:61Z</date>",
            "<date >2016-12-31T23:59:60Z</date>",
            "<date>2016-12-31T23:59:5&#57;Z</date>",
            "<date>2016-12-31T23:59:59.9999999999Z</date>",
            "<date>2016-12-31T24:00:00Z</date>",
            "<date>2016-12-31t23:59:59Z</date>",
            "<date> 2016-12-31T23:59:59Z</date>",
        ] {
            assert_eq!(
                RawMessage::parse(xml_text(bad)),
                Err(RawError::XmlDate),
                "{bad}"
            );
        }
        for good in [
            "<date>2016-12-31T23:59:59Z</date>",
            "<date>2016-12-31T23:59:59.5+01:00</date>",
            "<dict><key>dates</key><string>x</string></dict>",
        ] {
            assert!(RawMessage::parse(xml_text(good)).is_ok(), "{good}");
        }
    }

    /// Review round 6: the reader reads the local name of a prefixed element, so a prefixed
    /// date skipped the date check.
    #[test]
    fn a_prefixed_element_is_refused() {
        for bad in [
            r#"<p:date xmlns:p="u">2016-12-31T23:59:60Z</p:date>"#,
            r#"<p:string xmlns:p="u">A</p:string>"#,
            "<array><p:true/></array>",
        ] {
            assert_eq!(
                RawMessage::parse(xml_text(bad)),
                Err(RawError::XmlForm("a prefixed element")),
                "{bad}"
            );
        }
    }

    /// Review round 6: the reader drops an entity it does not know, so `A&foo;B` read as `AB`.
    #[test]
    fn an_unknown_entity_is_refused() {
        assert_eq!(
            RawMessage::parse(xml_text("<string>A&foo;B</string>")),
            Err(RawError::XmlForm("an unknown entity"))
        );
        let known = xml_text("<string>&lt;&gt;&amp;&quot;&apos;&#65;&#x42;</string>");
        let m = RawMessage::parse(known).unwrap();
        assert_eq!(m.value(), &Value::String("<>&\"'AB".into()));
    }

    /// Review round 6: the reader drops comments, processing instructions and a nested
    /// `<plist>`, so each read as the text around it.
    #[test]
    fn comments_instructions_and_nested_plists_are_refused() {
        for (bad, what) in [
            ("<string>A<!--x-->B</string>", "a comment"),
            (
                "<array><!-- <date>2016-12-31T23:59:60Z</date> --></array>",
                "a comment",
            ),
            ("<string>A<?x y?>B</string>", "a processing instruction"),
            (
                "<array><plist><string>A</string></plist></array>",
                "an unknown element",
            ),
        ] {
            assert_eq!(
                RawMessage::parse(xml_text(bad)),
                Err(RawError::XmlForm(what)),
                "{bad}"
            );
        }
        let before_root = Bytes::from_static(b"<!--x--><plist><string>A</string></plist>");
        assert_eq!(
            RawMessage::parse(before_root),
            Err(RawError::XmlForm("a comment"))
        );
    }

    /// Only the plist DTD shape: the declaration, the plist DOCTYPE, one `<plist>` root,
    /// `version` as its only attribute, no text between elements, typed scalars in strict form.
    #[test]
    fn xml_outside_the_plist_grammar_is_refused() {
        let doctype = r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#;
        let ok = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{doctype}\n<plist version=\"1.0\">\n\t<dict>\n\t\t<key>a</key>\n\t\t<integer>-12</integer>\n\t\t<key>b</key>\n\t\t<real>1.5e3</real>\n\t\t<key>c</key>\n\t\t<true/>\n\t\t<key>d</key>\n\t\t<data>AAE=</data>\n\t\t<key>e</key>\n\t\t<array/>\n\t</dict>\n</plist>\n"
        );
        assert!(RawMessage::parse(Bytes::from(ok)).is_ok());
        let doc = |body: &str| Bytes::from(format!("<plist>{body}</plist>"));
        for (bad, what) in [
            ("<dict><key>a</key></dict>", "a key without a value"),
            ("<dict><string>a</string></dict>", "an element out of place"),
            ("<string a=\"1\">x</string>", "an attribute"),
            ("<foo/>", "an unknown element"),
            ("x<string>a</string>", "text outside a scalar"),
            (
                "<string>a</string><string>b</string>",
                "an element out of place",
            ),
            ("<array>&#32;</array>", "a reference outside a string"),
            ("<true>x</true>", "text in true or false"),
            ("<integer>0x10</integer>", "an integer outside -?[0-9]+"),
            ("<integer>+1</integer>", "an integer outside -?[0-9]+"),
            ("<real>1e400</real>", "a real outside the strict form"),
            ("<real>1e-400</real>", "a real outside the strict form"),
            ("<real>nan</real>", "a real outside the strict form"),
            ("<real>.5</real>", "a real outside the strict form"),
            (
                "<real>0.10000000000000001</real>",
                "a real not in its shortest form",
            ),
            (
                "<real>1.0000000000000001</real>",
                "a real not in its shortest form",
            ),
            ("<real>4.9e-324</real>", "a real not in its shortest form"),
            ("", "an empty plist"),
        ] {
            assert_eq!(
                RawMessage::parse(doc(bad)),
                Err(RawError::XmlForm(what)),
                "{bad}"
            );
        }
        for (bad, what) in [
            (
                "<plist version=\"2.0\"><true/></plist>".to_owned(),
                "an attribute",
            ),
            (
                "<!DOCTYPE plist [<!ENTITY foo \"x\">]><plist><true/></plist>".to_owned(),
                "a DOCTYPE other than the plist one",
            ),
            (
                format!("{doctype}{doctype}<plist><true/></plist>"),
                "a DOCTYPE other than the plist one",
            ),
            (
                "<?xml version=\"1.1\"?><plist><true/></plist>".to_owned(),
                "an XML declaration other than version 1.0 in UTF-8",
            ),
            (
                "<array><true/></array>".to_owned(),
                "an element out of place",
            ),
            (
                "<plist><true/></plist><plist><true/></plist>".to_owned(),
                "an element out of place",
            ),
        ] {
            assert_eq!(
                RawMessage::parse(Bytes::from(bad.clone())),
                Err(RawError::XmlForm(what)),
                "{bad}"
            );
        }
    }

    /// A real reads as the nearest `f64`. `0.1` and `0.10000000000000001` round to one `f64`:
    /// only the shortest form reads, so two texts that read as one value are one decimal.
    #[test]
    fn a_real_reads_only_in_its_shortest_form() {
        let real = |t: &str| {
            RawMessage::parse(Bytes::from(format!("<plist><real>{t}</real></plist>")))
                .map(|m| m.value().as_real().map(f64::to_bits))
        };
        assert_eq!(
            "0.1".parse::<f64>().unwrap(),
            "0.10000000000000001".parse::<f64>().unwrap()
        );
        for (ok, v) in [
            ("0.1", 0.1_f64),
            ("1.50", 1.5),
            ("15e-1", 1.5),
            ("0.0015E3", 1.5),
            ("-2.5", -2.5),
            ("5e-324", 5e-324),
            ("1e300", 1e300),
            ("0.0", 0.0),
            ("-0.0", -0.0),
            ("0e5", 0.0),
        ] {
            assert_eq!(real(ok), Ok(Some(v.to_bits())), "{ok}");
        }
        // `0.30000000000000004` is the shortest form of `0.1 + 0.2`, so it reads; one more
        // digit does not.
        assert_eq!(
            real("0.30000000000000004"),
            Ok(Some((0.1_f64 + 0.2).to_bits()))
        );
        for bad in [
            "0.10000000000000001",
            "1.00000000000000001",
            "0.300000000000000044",
        ] {
            assert_eq!(
                real(bad),
                Err(RawError::XmlForm("a real not in its shortest form")),
                "{bad}"
            );
        }
    }

    /// A date fraction `SystemTime` cannot keep here would read as the date one tick before.
    #[test]
    fn an_xml_date_fraction_below_the_tick_is_refused() {
        let ns = RawMessage::parse(xml_text("<date>2016-12-31T23:59:59.000000001Z</date>"));
        if system_time_tick() == 1 {
            assert!(ns.is_ok());
        } else {
            assert_eq!(ns, Err(RawError::XmlDate));
        }
        assert!(RawMessage::parse(xml_text("<date>2016-12-31T23:59:59.5Z</date>")).is_ok());
        assert!(RawMessage::parse(xml_text("<date>1960-01-01T00:00:00.25Z</date>")).is_ok());
    }

    /// Review round 6: `plist` widens a 4-byte real to 8 bytes, and the widening quiets a NaN:
    /// `0x7f800001` and `0x7fc00001` both read as `0x7ff8000020000000`.
    #[test]
    fn a_four_byte_nan_is_refused() {
        let f32_object = |bits: u32| one_object(0x22, &bits.to_be_bytes());
        for bits in [0x7f80_0001, 0x7fc0_0001, 0xffc0_0000] {
            assert_eq!(RawReply::parse(f32_object(bits)), Err(RawError::FloatNan));
            assert_eq!(RawMessage::parse(f32_object(bits)), Err(RawError::FloatNan));
        }
        // Every other 4-byte real widens exactly.
        for x in [1.5f32, -0.0, f32::INFINITY, f32::MIN_POSITIVE / 2.0] {
            let r = RawReply::parse(f32_object(x.to_bits())).unwrap();
            assert_eq!(r.value(), &Value::Real(f64::from(x)));
        }
        // An 8-byte NaN reads bit for bit, payload and sign included.
        for bits in [
            0x7ff0_0000_0000_0001u64,
            0x7ff8_0000_0000_0001,
            0xfff8_0000_0000_0000,
        ] {
            let r = RawReply::parse(one_object(0x23, &bits.to_be_bytes())).unwrap();
            let Value::Real(x) = r.value() else {
                panic!("a real")
            };
            assert_eq!(x.to_bits(), bits);
        }
    }

    #[test]
    fn a_message_reads_binary_too_and_never_non_utf8_text() {
        let m = RawMessage::parse(xml("<string>AB</string>")).unwrap();
        assert_eq!(m.value(), &Value::String("AB".into()));
        assert_eq!(
            RawMessage::parse(Bytes::from_static(b"<plist>\xff</plist>")),
            Err(RawError::NotUtf8)
        );
        assert_eq!(
            RawMessage::parse(date_bits(-0.0)),
            Err(RawError::NonCanonicalDate)
        );
    }

    #[test]
    fn binary_strings_are_strict() {
        assert!(matches!(
            RawReply::parse(one_object(0x52, b"\xffA")),
            Err(RawError::Plist(_))
        ));
        // A lone UTF-16 surrogate.
        assert!(matches!(
            RawReply::parse(one_object(0x61, &[0xd8, 0x3d])),
            Err(RawError::Plist(_))
        ));
        let ok = RawReply::parse(one_object(0x52, b"AB")).unwrap();
        assert_eq!(ok.value(), &Value::String("AB".into()));
    }

    #[test]
    fn two_encodings_of_one_date_are_refused() {
        assert!(RawReply::parse(date_bits(0.0)).is_ok());
        assert_eq!(
            RawReply::parse(date_bits(-0.0)),
            Err(RawError::NonCanonicalDate)
        );
        // Under 1 ns apart: both would read as 2001-01-01T00:00:00Z.
        assert!(RawReply::parse(date_bits(1e-12)).is_err());
        let near = 1000.0f64;
        let next = f64::from_bits(near.to_bits() + 1);
        let accepted = [near, next]
            .iter()
            .filter(|s| RawReply::parse(date_bits(**s)).is_ok())
            .count();
        assert_eq!(accepted, 1, "one of two dates 0.1 ps apart");
        assert!(RawReply::parse(date_bits(f64::NAN)).is_err());
    }

    /// Our back-conversion is the one `plist` writes. A date it writes reads back to the same
    /// bytes where `SystemTime` keeps its f64 seconds, and is refused as non-canonical where it
    /// does not (100 ns ticks on Windows).
    #[test]
    fn canonical_dates_agree_with_the_plist_writer() {
        let epoch = UNIX_EPOCH + PLIST_EPOCH;
        let tick = system_time_tick();
        let (mut read_back, mut refused) = (0, 0);
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for i in 0..4000u64 {
            let secs = match i % 4 {
                0 => 600_000_000 + next() % 300_000_000,
                1 => next() % 4_000_000_000,
                2 => next() % 1000,
                _ => next() % 100_000,
            };
            let nanos = u32::try_from(next() % 1_000_000_000).unwrap();
            let d = Duration::new(secs, if i % 8 == 0 { 0 } else { nanos });
            // `SystemTime` on Windows cannot hold dates before 1601: skip those.
            for t in [epoch.checked_add(d), epoch.checked_sub(d)]
                .into_iter()
                .flatten()
            {
                let mut out = Vec::new();
                Value::Date(t.into()).to_writer_binary(&mut out).unwrap();
                let at = out.iter().position(|&b| b == 0x33).unwrap();
                let written = f64::from_be_bytes(out[at + 1..at + 9].try_into().unwrap());
                assert_eq!(written.to_bits(), plist_seconds(t).to_bits());
                let parsed = RawReply::parse(Bytes::from(out.clone()));
                if !date_round_trips(written, tick) {
                    assert_eq!(parsed, Err(RawError::NonCanonicalDate));
                    refused += 1;
                    continue;
                }
                // Read and written again: the same bytes.
                let mut again = Vec::new();
                parsed
                    .unwrap()
                    .value()
                    .to_writer_binary(&mut again)
                    .unwrap();
                assert_eq!(again, out);
                read_back += 1;
            }
        }
        assert!(read_back + refused >= 4000);
        // Whole seconds read back on every platform; with 1 ns steps every date does.
        assert!(read_back >= 1000, "{read_back} read back");
        if tick == 1 {
            assert_eq!(refused, 0);
        }
        // A real-phone-like `iconModDate` with a fraction.
        let phone = 752_000_000.123_456_7;
        assert_eq!(
            RawReply::parse(date_bits(phone)).is_ok(),
            date_round_trips(phone, tick)
        );
    }

    /// Dates Windows CI refused: they read back with 1 ns steps and not with 100 ns ticks.
    #[test]
    fn the_system_time_step_decides_which_fractions_read_back() {
        let tick = system_time_tick();
        assert!(tick == 1 || tick == 100, "SystemTime steps {tick} ns");
        for bits in [
            4_740_223_732_801_749_594u64,
            4_739_253_320_282_072_416,
            4_741_800_387_009_373_536,
            13_962_119_602_029_077_725,
        ] {
            let secs = f64::from_bits(bits);
            assert!(date_round_trips(secs, 1), "{secs}");
            assert!(!date_round_trips(secs, 100), "{secs}");
            let parsed = RawReply::parse(date_bits(secs));
            if tick == 1 {
                assert!(parsed.is_ok());
            } else {
                assert_eq!(parsed, Err(RawError::NonCanonicalDate));
            }
        }
        // Whole seconds and steps of 1/128 s read back with either step.
        for secs in [
            0.0,
            -1.0,
            752_000_000.0,
            752_000_000.5,
            -978_307_199.992_187_5,
        ] {
            assert!(date_round_trips(secs, 1) && date_round_trips(secs, 100));
            assert!(RawReply::parse(date_bits(secs)).is_ok(), "{secs}");
        }
    }
}
