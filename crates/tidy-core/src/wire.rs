//! Wire encode (O§2.2, O§5): switches, date normalization, the request and its frame.
//!
//! No clock, no I/O. A device crate sends the framed bytes as they are.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use plist::{Date, Dictionary, Value};

/// How the encoder writes dates (P33, OQ3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DatePrecision {
    /// Every `Date` is cut to whole seconds before it goes out. `idevice` says devices reject
    /// high-precision dates, and pymobiledevice3's XML writer emits whole seconds `[inf]`.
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

/// Set every `Date` in `value` to a whole second (P33), at any depth. Written in one place so no
/// encoder path can skip it. Iterative: a deep value cannot overflow the stack.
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

/// The frame or the request could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// The XML does not fit the 4-byte length of a frame.
    #[error("the request is {0} bytes, over the 4 GiB frame limit")]
    TooLarge(usize),
    /// `plist` could not write the value. Not reachable for the values tidy builds.
    #[error("the request could not be written as a plist")]
    Xml,
}

/// The request `{command: "setIconState", iconState}` in `format`, then a frame: the length of
/// the plist as 4 bytes big-endian, then the plist (spec §1.2, §5.1).
pub fn frame_set_icon_state(state: &Value, format: PlistFormat) -> Result<Bytes, FrameError> {
    let mut request = Dictionary::new();
    request.insert(
        "command".to_owned(),
        Value::String("setIconState".to_owned()),
    );
    request.insert("iconState".to_owned(), state.clone());
    let mut xml = Vec::new();
    let request = Value::Dictionary(request);
    match format {
        PlistFormat::Xml => request.to_writer_xml(&mut xml),
        PlistFormat::Binary => request.to_writer_binary(&mut xml),
    }
    .map_err(|_| FrameError::Xml)?;
    let len = u32::try_from(xml.len()).map_err(|_| FrameError::TooLarge(xml.len()))?;
    let mut out = Vec::with_capacity(4 + xml.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&xml);
    Ok(Bytes::from(out))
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
