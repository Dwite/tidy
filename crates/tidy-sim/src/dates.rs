//! Plist dates on the wire and in storage.
//!
//! plist `Date` wraps `SystemTime`: nanoseconds on macOS, 100 ns ticks on Windows. A check on a parsed
//! date would see a different value on each platform and miss a fraction below the tick. So the strict
//! oracle reads the date as the wire carries it (the XML lexeme, the binary f64), and only storage uses the
//! 100 ns grid.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use plist::{Date, Value};

/// True if every date in the plist `bytes` is a whole second as sent: an XML `<date>` reads
/// `YYYY-MM-DDTHH:MM:SSZ`, a binary date's f64 has no fraction. Bytes that are not a well-formed plist
/// pass; the parser reports them.
pub(crate) fn all_whole_seconds(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"bplist00") {
        binary_dates_whole(bytes)
    } else {
        xml_dates_whole(bytes)
    }
}

/// Every date object in the binary object table. The trailer is the last 32 bytes: offset size at 6,
/// object count at 8..16, offset table start at 24..32. A date object is marker `0x33` and a big-endian
/// f64 of seconds since 2001-01-01.
fn binary_dates_whole(b: &[u8]) -> bool {
    let Some(trailer) = b.len().checked_sub(32).and_then(|at| b.get(at..)) else {
        return true;
    };
    let be = |s: &[u8]| s.iter().fold(0u64, |n, &x| n << 8 | u64::from(x));
    let offset_size = usize::from(trailer[6]);
    let (Ok(count), Ok(table)) = (
        usize::try_from(be(&trailer[8..16])),
        usize::try_from(be(&trailer[24..32])),
    ) else {
        return true;
    };
    if !(1..=8).contains(&offset_size) {
        return true;
    }
    let Some(offsets) = count
        .checked_mul(offset_size)
        .and_then(|n| table.checked_add(n))
        .and_then(|end| b.get(table..end))
    else {
        return true;
    };
    offsets.chunks_exact(offset_size).all(|o| {
        let object = usize::try_from(be(o)).ok().and_then(|at| b.get(at..));
        match object.and_then(<[u8]>::split_first) {
            Some((0x33, rest)) => rest
                .first_chunk::<8>()
                .is_none_or(|f| f64::from_be_bytes(*f).fract() == 0.0),
            _ => true,
        }
    })
}

/// Every `<date>` element's text. Comments, CDATA sections, processing instructions and the DOCTYPE are
/// skipped, so a `<date>` inside them is not read.
fn xml_dates_whole(mut rest: &[u8]) -> bool {
    while let Some(lt) = rest.iter().position(|&c| c == b'<') {
        rest = &rest[lt..];
        let skip_past: &[u8] = if rest.starts_with(b"<!--") {
            b"-->"
        } else if rest.starts_with(b"<![CDATA[") {
            b"]]>"
        } else if rest.starts_with(b"<?") {
            b"?>"
        } else if rest.starts_with(b"<!") {
            b">"
        } else if is_date_tag(rest) {
            let Some(gt) = find(rest, b">") else {
                return true;
            };
            if rest[gt - 1] == b'/' {
                // `<date/>` holds no whole-second lexeme.
                return false;
            }
            let text = &rest[gt + 1..];
            let Some(end) = find(text, b"</date") else {
                return true;
            };
            if !whole_second_lexeme(&text[..end]) {
                return false;
            }
            rest = &text[end..];
            continue;
        } else {
            rest = &rest[1..];
            continue;
        };
        let Some(at) = find(rest, skip_past) else {
            return true;
        };
        rest = &rest[at + skip_past.len()..];
    }
    true
}

fn is_date_tag(tag: &[u8]) -> bool {
    tag.starts_with(b"<date")
        && tag
            .get(5)
            .is_some_and(|&c| c == b'>' || c == b'/' || c.is_ascii_whitespace())
}

/// `YYYY-MM-DDTHH:MM:SSZ` exactly: no fraction, no offset, no padding.
fn whole_second_lexeme(text: &[u8]) -> bool {
    const FORM: &[u8; 20] = b"0000-00-00T00:00:00Z";
    text.len() == FORM.len()
        && text.iter().zip(FORM).all(|(&c, &f)| {
            if f == b'0' {
                c.is_ascii_digit()
            } else {
                c == f
            }
        })
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Move every date down to a whole 100 ns tick, for storage. Without this the same payload would store a
/// different date on macOS (nanoseconds) and Windows (100 ns ticks), and the next read would differ. Dates
/// before 1970 stay as they are; icon dates are later.
pub(crate) fn on_tick_grid(v: &mut Value) {
    match v {
        Value::Date(d) => {
            if let Ok(since) = SystemTime::from(*d).duration_since(UNIX_EPOCH) {
                let nanos = since.subsec_nanos();
                *d = Date::from(UNIX_EPOCH + Duration::new(since.as_secs(), nanos - nanos % 100));
            }
        }
        Value::Array(a) => a.iter_mut().for_each(on_tick_grid),
        Value::Dictionary(d) => d.values_mut().for_each(on_tick_grid),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xml(date: &str) -> Vec<u8> {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>d</key>{date}</dict></plist>"#
        )
        .into_bytes()
    }

    #[test]
    fn xml_lexemes() {
        assert!(all_whole_seconds(&xml("<date>2026-09-01T10:00:01Z</date>")));
        assert!(!all_whole_seconds(&xml(
            "<date>2026-09-01T10:00:01.5Z</date>"
        )));
        assert!(!all_whole_seconds(&xml(
            "<date>2026-09-01T10:00:01.000000001Z</date>"
        )));
        assert!(!all_whole_seconds(&xml(
            "<date>2026-09-01T10:00:01+00:00</date>"
        )));
        assert!(!all_whole_seconds(&xml(
            "<date> 2026-09-01T10:00:01Z</date>"
        )));
        assert!(!all_whole_seconds(&xml("<date/>")));
        // Not elements: a comment, CDATA inside a string, a lookalike tag name.
        assert!(all_whole_seconds(&xml(
            "<!-- <date>2026-09-01T10:00:01.5Z</date> --><string><![CDATA[<date>1.5</date>]]></string>"
        )));
        assert!(all_whole_seconds(&xml("<dateish>x</dateish>")));
    }

    #[test]
    fn binary_f64() {
        let date = |secs: f64| {
            let mut out = Vec::new();
            Value::Date(Date::from_xml_format("2001-01-01T00:00:01Z").unwrap())
                .to_writer_binary(&mut out)
                .unwrap();
            let at = out
                .windows(9)
                .position(|w| w[0] == 0x33 && w[1..] == 1.0f64.to_be_bytes())
                .unwrap();
            out[at + 1..at + 9].copy_from_slice(&secs.to_be_bytes());
            out
        };
        assert!(all_whole_seconds(&date(1.0)));
        assert!(all_whole_seconds(&date(-31.0)));
        assert!(!all_whole_seconds(&date(1.0 + 1e-9)));
        assert!(!all_whole_seconds(&date(f64::NAN)));
        assert!(all_whole_seconds(b"bplist00"));
    }
}
