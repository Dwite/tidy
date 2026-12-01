//! Wire encode (O§2.2, O§5): switches, date normalization, the request and its frame.
//!
//! No clock, no I/O. A device crate sends the framed bytes as they are.

use std::io::{self, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use plist::{Date, Dictionary, Value};

use crate::raw::{DecodeLimits, date_in_xml_range};

/// How the encoder writes dates (P33, OQ3).
///
/// Only the `iconModDate` of an icon tidy models (an app, an offloaded app, a web clip or a web
/// app) is ever cut. Every other date, and every date of a locked page, an opaque item or an
/// unknown icon, goes out exactly as read. When that date has a fraction, a phone that rejects
/// fractional dates ignores the whole write: tidy never alters data it does not own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DatePrecision {
    /// The `iconModDate` of a modeled icon is cut to whole seconds before it goes out. `idevice`
    /// says devices reject high-precision dates, and pymobiledevice3's XML writer emits whole
    /// seconds `[inf]`.
    #[default]
    Seconds,
    /// Dates go out as read. For the experiment that answers OQ3 on a phone.
    AsRead,
}

/// What goes into `ignored` for a hidden app (C1, OQ5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IgnoredHidden {
    /// Hidden apps are listed like any other app that is off the screen (IS).
    #[default]
    Include,
    /// Hidden apps are left out of `ignored` (HM).
    Exclude,
}

/// What happens when the target leaves a web clip or web app off the screen (C2, OQ7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WebItemRemoval {
    /// Validation refuses the layout (IS). SpringBoard puts such an item back (P10).
    #[default]
    Refuse,
    /// The item's id goes into `ignored` (HM). No phone test shows that this works.
    IgnoredList,
}

/// The form of the `iconState` of a write (spec §2.2, P1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StateForm {
    /// `{buttonBar, iconLists, ignored[, listUniqueIdentifiers, listMetadata]}`. The only form that
    /// can say which apps stay in the App Library (P1, P2) and that can carry pins.
    #[default]
    Dict,
    /// `[dock, page, ...]`, the form a read returns. The write carries no `ignored`, so
    /// SpringBoard puts every app it was not told about on a page (P1). Validation allows this
    /// form only when no app is off the screen and no pin or web item removal needs `Dict`. For
    /// the phone experiment that tests whether the form a read returns is also accepted back.
    List,
}

/// The plist format of the request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlistFormat {
    /// What `idevice`, pymobiledevice3 and IS send for `setIconState`: the only format with a
    /// working write on record.
    #[default]
    Xml,
    /// A binary plist, the format a read comes in. No source says a write in this format works
    /// `[inf]`. Dates are whole seconds in both formats.
    Binary,
}

/// The C1 to C9 switches that change the bytes of a write. They are copied into every backup and
/// journal record in a later PR, so a phone result traces back to them. The defaults are those of
/// `core-opus.md` §11.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireFlags {
    pub date_precision: DatePrecision,
    pub ignored_hidden: IgnoredHidden,
    pub web_item_removal: WebItemRemoval,
    /// Pins are written only when this is on and the grid is 4 x 6 (spec §6).
    pub pins_enabled: bool,
    pub state_form: StateForm,
    pub plist_format: PlistFormat,
}

impl Default for WireFlags {
    fn default() -> Self {
        Self {
            date_precision: DatePrecision::default(),
            ignored_hidden: IgnoredHidden::default(),
            web_item_removal: WebItemRemoval::default(),
            pins_enabled: true,
            state_form: StateForm::default(),
            plist_format: PlistFormat::default(),
        }
    }
}

/// `t` cut down to a whole second. A time before 1970 rounds toward the epoch's past, so the
/// result is never later than `t`.
fn whole_second(t: SystemTime) -> SystemTime {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => UNIX_EPOCH + Duration::from_secs(d.as_secs()),
        Err(e) => {
            let d = e.duration();
            let secs = d.as_secs() + u64::from(d.subsec_nanos() > 0);
            UNIX_EPOCH
                .checked_sub(Duration::from_secs(secs))
                .unwrap_or(t)
        }
    }
}

/// `d` cut down to a whole second (see [`DatePrecision::Seconds`]).
pub(crate) fn whole_second_date(d: Date) -> Date {
    Date::from(whole_second(SystemTime::from(d)))
}

/// `d` is held exactly by every form a date takes on the write path, so the phone keeps the
/// date that was sent (`selfcheck::Keep` rule K9):
///
/// - the XML text tidy writes: RFC 3339 with up to 9 fraction digits, exact for any `SystemTime`;
/// - a `SystemTime` on Windows, and the storage of the fake SpringBoard: whole 100 ns ticks;
/// - an `f64` of seconds since 2001: the phone's `CFAbsoluteTime`, a binary write, a binary
///   read back. Its seconds must be a binary fraction with at most 53 significant bits.
///
/// In nanoseconds: a multiple of 100 and of 5^9 (so that the seconds are `m / 2^9`), that is a
/// whole number of 1/128 s. Whole seconds always pass. In years 0000 to 9999 the count of
/// 1/128 s fits 53 bits. A date with any other fraction (a phone's `iconModDate`, say) is
/// refused when it would go out as read; the `iconModDate` of a modeled icon goes out cut to a
/// whole second ([`DatePrecision::Seconds`]).
pub(crate) fn date_survives_the_write(d: Date) -> bool {
    const TICK_NS: i128 = 100;
    const F64_NS: i128 = 1_953_125; // 5^9
    let nanos = match SystemTime::from(d).duration_since(UNIX_EPOCH) {
        Ok(after) => i128::try_from(after.as_nanos()).unwrap_or(i128::MAX),
        Err(e) => i128::try_from(e.duration().as_nanos()).map_or(i128::MIN, |n| -n),
    };
    nanos % TICK_NS == 0 && nanos % F64_NS == 0
}

/// Set every `Date` in `value` to a whole second (P33), at any depth. Iterative: a deep value
/// cannot overflow the stack. `build_payload` does not use it: it cuts only the `iconModDate` of
/// modeled icons (see [`DatePrecision`]). Tests use it to compare reads.
pub fn normalize_dates(value: &mut Value) {
    let mut work = vec![value];
    while let Some(v) = work.pop() {
        match v {
            Value::Date(d) => *d = Date::from(whole_second(SystemTime::from(*d))),
            Value::Array(items) => work.extend(items.iter_mut()),
            Value::Dictionary(dict) => work.extend(dict.iter_mut().map(|(_, v)| v)),
            _ => {}
        }
    }
}

/// Bounds on one `setIconState` request. Checked on the value before it is copied or written,
/// and again by the self-check, which parses the written bytes with these bounds.
///
/// The defaults match the documented limits of the fake SpringBoard (`tidy-sim` `apply.rs`:
/// nesting 32, 500 000 plist events) and the 16 MiB reply cap of the device crate. A real
/// phone's limits are not known `[inf]`: a request near them is refused, never sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteLimits {
    /// Largest plist of the request, in bytes, and largest expanded value (string, key and
    /// data bytes, plus one per other node, every reference counted).
    pub max_bytes: usize,
    /// Deepest nesting. The request dictionary is depth 1, the icon state depth 2.
    pub max_depth: usize,
    /// Most plist events: every value, every dictionary key and every end of a container.
    pub max_nodes: usize,
}

impl Default for WriteLimits {
    fn default() -> Self {
        Self {
            max_bytes: 16 * 1024 * 1024,
            max_depth: 32,
            max_nodes: 500_000,
        }
    }
}

impl WriteLimits {
    /// The same bounds for the parse of the written bytes.
    pub fn decode_limits(&self) -> DecodeLimits {
        DecodeLimits {
            max_bytes: self.max_bytes,
            max_depth: self.max_depth,
            max_nodes: self.max_nodes,
        }
    }
}

/// The frame or the request could not be made. Nothing was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// The XML does not fit the 4-byte length of a frame.
    #[error("the request is {0} bytes, over the 4 GiB frame limit")]
    TooLarge(usize),
    /// `plist` could not write the value. Not reachable for the values tidy builds.
    #[error("the request could not be written as a plist")]
    Xml,
    /// The request, or the value it expands to, is over [`WriteLimits::max_bytes`].
    #[error("the request is over {max} bytes")]
    OverLimit { max: usize },
    #[error("the request nests deeper than {max}")]
    TooDeep { max: usize },
    #[error("the request has more than {max} plist nodes")]
    TooManyNodes { max: usize },
    /// A date outside years 0000 to 9999: an XML plist cannot hold it.
    #[error("the request has a date outside years 0000 to 9999")]
    DateOutOfRange,
}

/// What one plist value adds to a request on its own, its children not included: events
/// (the value, every dictionary key, the end of a container) and expanded bytes (string, key
/// and data bytes, one per other event). The same counts as the parse in
/// [`crate::RawMessage::parse_with`].
fn own_cost(v: &Value) -> (usize, usize) {
    match v {
        Value::String(s) => (1, s.len()),
        Value::Data(d) => (1, d.len()),
        Value::Array(_) => (2, 2),
        Value::Dictionary(d) => dict_cost(d),
        _ => (1, 1),
    }
}

fn dict_cost(d: &Dictionary) -> (usize, usize) {
    let keys = d.keys().fold(0usize, |n, k| n.saturating_add(k.len()));
    (2 + d.len(), keys.saturating_add(2))
}

/// The request around the icon state: 5 events (dictionary, 2 keys, the command string, end)
/// and its key and command bytes.
const REQUEST_COST: (usize, usize) = (
    5,
    "command".len() + "setIconState".len() + "iconState".len() + 2,
);

/// Running totals of a request while it is assembled: events, expanded bytes, nesting and
/// date range, the same rule [`frame_within`] checks on the finished state. The encoder charges
/// each part before it copies it, generated keys and the `ignored` list included, so a request
/// over [`WriteLimits`] stops before the copy, not after.
///
/// Depth is that of the request: the request dictionary is 1, the icon state 2.
pub(crate) struct Budget {
    nodes: usize,
    expanded: usize,
    limits: WriteLimits,
}

impl Budget {
    pub(crate) fn new(limits: &WriteLimits) -> Self {
        Self {
            nodes: REQUEST_COST.0,
            expanded: REQUEST_COST.1,
            limits: *limits,
        }
    }

    fn add(&mut self, (nodes, expanded): (usize, usize)) -> Result<(), FrameError> {
        self.nodes = self.nodes.saturating_add(nodes);
        self.expanded = self.expanded.saturating_add(expanded);
        if self.nodes > self.limits.max_nodes {
            return Err(FrameError::TooManyNodes {
                max: self.limits.max_nodes,
            });
        }
        if self.expanded > self.limits.max_bytes {
            return Err(FrameError::OverLimit {
                max: self.limits.max_bytes,
            });
        }
        Ok(())
    }

    fn nest(&self, depth: usize) -> Result<(), FrameError> {
        if depth > self.limits.max_depth {
            return Err(FrameError::TooDeep {
                max: self.limits.max_depth,
            });
        }
        Ok(())
    }

    /// Charge `v`, a value at `depth`, and everything in it. Stops at the first limit it passes.
    pub(crate) fn charge(&mut self, v: &Value, depth: usize) -> Result<(), FrameError> {
        let mut work = vec![(v, depth)];
        while let Some((v, depth)) = work.pop() {
            self.add(own_cost(v))?;
            match v {
                Value::Array(items) => {
                    self.nest(depth)?;
                    work.extend(items.iter().map(|x| (x, depth + 1)));
                }
                Value::Dictionary(d) => {
                    self.nest(depth)?;
                    work.extend(d.values().map(|x| (x, depth + 1)));
                }
                Value::Date(d) if !date_in_xml_range(*d) => return Err(FrameError::DateOutOfRange),
                _ => {}
            }
        }
        Ok(())
    }

    /// [`Budget::charge`] for a dictionary not wrapped in a [`Value`].
    pub(crate) fn charge_dict(&mut self, d: &Dictionary, depth: usize) -> Result<(), FrameError> {
        self.charge_dict_without(d, depth, None)
    }

    /// [`Budget::charge_dict`] without the value of key `replaced`, which goes out with another
    /// value that the caller charges. The key itself is charged.
    pub(crate) fn charge_dict_without(
        &mut self,
        d: &Dictionary,
        depth: usize,
        replaced: Option<&str>,
    ) -> Result<(), FrameError> {
        self.add(dict_cost(d))?;
        self.nest(depth)?;
        d.iter()
            .filter(|(k, _)| Some(k.as_str()) != replaced)
            .try_for_each(|(_, v)| self.charge(v, depth + 1))
    }

    /// An empty array or dictionary at `depth`: its start and end. Its items and keys are
    /// charged on their own.
    pub(crate) fn shell(&mut self, depth: usize) -> Result<(), FrameError> {
        self.add((2, 2))?;
        self.nest(depth)
    }

    /// One dictionary key, or one string.
    pub(crate) fn text(&mut self, s: &str) -> Result<(), FrameError> {
        self.text_of_len(s.len())
    }

    /// One dictionary key or string of `len` bytes, charged before it exists.
    pub(crate) fn text_of_len(&mut self, len: usize) -> Result<(), FrameError> {
        self.add((1, len))
    }

    /// One integer, real, Boolean or date that is not checked for range.
    pub(crate) fn scalar(&mut self) -> Result<(), FrameError> {
        self.add((1, 1))
    }

    /// Events and expanded bytes charged so far.
    #[cfg(test)]
    pub(crate) fn totals(&self) -> (usize, usize) {
        (self.nodes, self.expanded)
    }
}

/// Walk `state` as the icon state of a request (depth 2) and check it against `limits`, before
/// anything copies or writes it. Counts match the parse in [`crate::RawMessage::parse_with`].
fn check_request(state: &Value, limits: &WriteLimits) -> Result<(), FrameError> {
    Budget::new(limits).charge(state, 2)
}

/// A buffer that refuses to grow past `max` bytes.
struct Capped {
    buf: Vec<u8>,
    max: usize,
    over: bool,
}

impl Write for Capped {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.buf.len().saturating_add(b.len()) > self.max {
            self.over = true;
            return Err(io::Error::other("over the request limit"));
        }
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The request `{command: "setIconState", iconState}` in `format`, then a frame: the length of
/// the plist as 4 bytes big-endian, then the plist (spec §1.2, §5.1). Bounded by
/// [`WriteLimits::default`].
pub fn frame_set_icon_state(state: &Value, format: PlistFormat) -> Result<Bytes, FrameError> {
    frame_within(state, format, &WriteLimits::default())
}

/// [`frame_set_icon_state`] with explicit limits. The value is checked before it is copied, and
/// the writer stops at `limits.max_bytes`, so neither the copy nor the buffer outgrows them.
pub fn frame_within(
    state: &Value,
    format: PlistFormat,
    limits: &WriteLimits,
) -> Result<Bytes, FrameError> {
    check_request(state, limits)?;
    let mut request = Dictionary::new();
    request.insert(
        "command".to_owned(),
        Value::String("setIconState".to_owned()),
    );
    request.insert("iconState".to_owned(), state.clone());
    let request = Value::Dictionary(request);
    let mut out = Capped {
        buf: vec![0; 4],
        max: limits.max_bytes.saturating_add(4),
        over: false,
    };
    let written = match format {
        PlistFormat::Xml => request.to_writer_xml(&mut out),
        PlistFormat::Binary => request.to_writer_binary(&mut out),
    };
    if out.over {
        return Err(FrameError::OverLimit {
            max: limits.max_bytes,
        });
    }
    written.map_err(|_| FrameError::Xml)?;
    let body = out.buf.len() - 4;
    let len = u32::try_from(body).map_err(|_| FrameError::TooLarge(body))?;
    out.buf[..4].copy_from_slice(&len.to_be_bytes());
    Ok(Bytes::from(out.buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(text: &str) -> Value {
        Value::Date(Date::from_xml_format(text).unwrap())
    }

    fn xml_of(v: &Value) -> String {
        let mut out = Vec::new();
        v.to_writer_xml(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn dates_are_cut_to_whole_seconds_at_any_depth() {
        let mut inner = Dictionary::new();
        inner.insert("d".to_owned(), date("2026-09-01T10:00:05.875Z"));
        let mut v = Value::Array(vec![
            date("2026-09-01T10:00:01.125Z"),
            Value::Dictionary(inner),
        ]);
        normalize_dates(&mut v);
        let xml = xml_of(&v);
        assert!(xml.contains("<date>2026-09-01T10:00:01Z</date>"), "{xml}");
        assert!(xml.contains("<date>2026-09-01T10:00:05Z</date>"), "{xml}");
    }

    #[test]
    fn a_whole_second_date_is_unchanged() {
        let mut v = date("2026-09-01T10:00:01Z");
        normalize_dates(&mut v);
        assert_eq!(v, date("2026-09-01T10:00:01Z"));
    }

    #[test]
    fn a_date_before_1970_never_moves_later() {
        let mut v = date("1969-12-31T23:59:58.500Z");
        normalize_dates(&mut v);
        assert_eq!(v, date("1969-12-31T23:59:58Z"));
    }

    #[test]
    fn the_frame_starts_with_the_xml_length() {
        let state = Value::Array(vec![Value::String("x".to_owned())]);
        let framed = frame_set_icon_state(&state, PlistFormat::Xml).unwrap();
        let len = u32::from_be_bytes(framed[..4].try_into().unwrap());
        assert_eq!(usize::try_from(len).unwrap(), framed.len() - 4);
        let body = std::str::from_utf8(&framed[4..]).unwrap();
        assert!(body.contains("<key>command</key>"), "{body}");
        assert!(body.contains("<string>setIconState</string>"), "{body}");
        assert!(body.contains("<key>iconState</key>"), "{body}");
    }

    #[test]
    fn a_binary_frame_holds_a_binary_plist() {
        let state = Value::Array(vec![date("2026-09-01T10:00:01Z")]);
        let framed = frame_set_icon_state(&state, PlistFormat::Binary).unwrap();
        let len = u32::from_be_bytes(framed[..4].try_into().unwrap());
        assert_eq!(usize::try_from(len).unwrap(), framed.len() - 4);
        assert!(framed[4..].starts_with(b"bplist00"));
        let back = Value::from_reader(std::io::Cursor::new(&framed[4..])).unwrap();
        let state = back
            .as_dictionary()
            .unwrap()
            .get("iconState")
            .unwrap()
            .clone();
        assert_eq!(state, Value::Array(vec![date("2026-09-01T10:00:01Z")]));
    }

    #[test]
    fn defaults_are_the_design_defaults() {
        let f = WireFlags::default();
        assert_eq!(f.date_precision, DatePrecision::Seconds);
        assert_eq!(f.ignored_hidden, IgnoredHidden::Include);
        assert_eq!(f.web_item_removal, WebItemRemoval::Refuse);
        assert!(f.pins_enabled);
        assert_eq!(f.state_form, StateForm::Dict);
        assert_eq!(f.plist_format, PlistFormat::Xml);
    }
}
