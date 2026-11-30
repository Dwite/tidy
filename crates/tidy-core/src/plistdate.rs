//! Dates checked on the bytes, before `plist` reads them (G2).
//!
//! `plist` turns an XML date into a `SystemTime` through the `time` crate, and two inputs panic
//! there instead of failing: a date whose UTC form leaves years 0000 to 9999 (for example
//! `9999-12-31T23:30:00-01:00`), and, on Windows, a date before 1601, which `SystemTime` cannot
//! hold there. A binary date outside the range fails with an untyped error.
//!
//! [`check`] finds every date in the bytes first and returns [`RawError::DateOutOfRange`] for one
//! outside years 0000 to 9999 or outside what `SystemTime` holds on this platform. The XML scan
//! over-approximates: it may look at text `plist` would not read as a date, and it refuses date
//! text it cannot read itself, so `plist` only ever sees XML dates this module has checked.

use std::time::{Duration, UNIX_EPOCH};

use crate::raw::{FIRST_XML_SECOND, LAST_XML_SECOND, RawError};

/// 2001-01-01T00:00:00Z, the binary plist epoch, in seconds after the Unix epoch.
const PLIST_EPOCH: f64 = 978_307_200.0;
/// [`FIRST_XML_SECOND`] and one past [`LAST_XML_SECOND`], as `f64`, after the Unix epoch.
const FIRST_F64: f64 = -62_167_219_200.0;
const END_F64: f64 = 253_402_300_800.0;

/// Every date in `bytes` (binary or XML plist) is in years 0000 to 9999 and fits a
/// `SystemTime` here.
pub(crate) fn check(bytes: &[u8]) -> Result<(), RawError> {
    if bytes.starts_with(b"bplist00") {
        binary(bytes)
    } else {
        xml(bytes)
    }
}

/// A date `before` seconds before the Unix epoch, plus a second for a fraction, fits a
/// `SystemTime` (Windows starts at 1601).
fn holds_before_epoch(before: Duration) -> bool {
    before
        .checked_add(Duration::from_secs(1))
        .and_then(|d| UNIX_EPOCH.checked_sub(d))
        .is_some()
}

fn f64_in_range(unix: f64) -> bool {
    // NaN is in no range.
    (FIRST_F64..END_F64).contains(&unix)
        && (unix >= 0.0 || Duration::try_from_secs_f64(-unix).is_ok_and(holds_before_epoch))
}

fn int_in_range(unix: i64) -> bool {
    let first = i64::try_from(FIRST_XML_SECOND).map_or(i64::MIN, |s| -s);
    let last = i64::try_from(LAST_XML_SECOND).unwrap_or(i64::MAX);
    (first..=last).contains(&unix)
        && (unix >= 0 || holds_before_epoch(Duration::from_secs(unix.unsigned_abs())))
}

/// Every date object of a binary plist: marker `0x33`, then a big-endian `f64` of seconds since
/// 2001. Objects come from the offset table. A table that does not fit the bytes stops the scan:
/// `plist` refuses such a file itself.
fn binary(b: &[u8]) -> Result<(), RawError> {
    let Some(trailer) = b.len().checked_sub(32).and_then(|t| b.get(t..)) else {
        return Ok(());
    };
    let size = usize::from(trailer[6]);
    let be = |x: &[u8]| x.iter().fold(0u64, |n, byte| n << 8 | u64::from(*byte));
    let count = be(&trailer[8..16]);
    let table = be(&trailer[24..32]);
    if !(1..=8).contains(&size) {
        return Ok(());
    }
    for k in 0..count {
        let at = k
            .checked_mul(size as u64)
            .and_then(|x| x.checked_add(table))
            .and_then(|x| usize::try_from(x).ok());
        let Some(field) = at.and_then(|at| b.get(at..at.checked_add(size)?)) else {
            return Ok(());
        };
        let Ok(object) = usize::try_from(be(field)) else {
            continue;
        };
        if b.get(object) != Some(&0x33) {
            continue;
        }
        let Some(raw) = object
            .checked_add(1)
            .and_then(|start| b.get(start..start.checked_add(8)?))
            .and_then(|r| <[u8; 8]>::try_from(r).ok())
        else {
            continue;
        };
        if !f64_in_range(f64::from_be_bytes(raw) + PLIST_EPOCH) {
            return Err(RawError::DateOutOfRange);
        }
    }
    Ok(())
}

fn unreadable() -> RawError {
    RawError::Plist(std::sync::Arc::from("a date tidy cannot read"))
}

/// Every element whose local name is `date`, as `plist` finds them: its text up to the closing
/// tag must be a date [`rfc3339`] reads, in range.
fn xml(b: &[u8]) -> Result<(), RawError> {
    let find = |from: usize, byte: u8| {
        b.get(from..)?
            .iter()
            .position(|c| *c == byte)
            .map(|p| from + p)
    };
    let mut at = 0;
    while let Some(lt) = find(at, b'<') {
        let mut name = lt + 1;
        while b.get(name).is_some_and(u8::is_ascii_whitespace) {
            name += 1;
        }
        let end = b[name..]
            .iter()
            .position(|c| c.is_ascii_whitespace() || matches!(c, b'>' | b'/'))
            .map_or(b.len(), |p| name + p);
        at = end.max(lt + 1);
        let tag = &b[name..end];
        let local = tag.rsplit(|c| *c == b':').next().unwrap_or(tag);
        if local != b"date" {
            continue;
        }
        let Some(gt) = find(end, b'>') else {
            return Ok(());
        };
        if b[gt - 1] == b'/' {
            // `<date/>`: empty text, which `plist` refuses as a date.
            continue;
        }
        let text_end = find(gt + 1, b'<').unwrap_or(b.len());
        if !b[text_end..].starts_with(b"</") {
            return Err(unreadable());
        }
        let unix = rfc3339(&b[gt + 1..text_end]).ok_or_else(unreadable)?;
        if !int_in_range(unix) {
            return Err(RawError::DateOutOfRange);
        }
        at = text_end;
    }
    Ok(())
}

/// Whole seconds after the Unix epoch (negative before it) of an RFC 3339 date with a 4-digit
/// year: `YYYY-MM-DDTHH:MM:SS`, an optional fraction, then `Z` or `+HH:MM` / `-HH:MM`. A
/// fraction is cut, which [`int_in_range`] allows for. `None` for any other text.
fn rfc3339(t: &[u8]) -> Option<i64> {
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let digits = t.get(range)?;
        digits.iter().try_fold(0i64, |n, c| {
            c.is_ascii_digit().then(|| n * 10 + i64::from(c - b'0'))
        })
    };
    let at = |i: usize, want: &[u8]| t.get(i).is_some_and(|c| want.contains(c));
    let ok = at(4, b"-") && at(7, b"-") && at(10, b"Tt") && at(13, b":") && at(16, b":");
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut i = 19;
    if at(i, b".") {
        let start = i + 1;
        i = start;
        while t.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    let offset = if at(i, b"Zz") {
        i += 1;
        0
    } else if at(i, b"+-") && at(i + 3, b":") {
        let sign = if t[i] == b'-' { -1 } else { 1 };
        let (h, m) = (num(i + 1..i + 3)?, num(i + 4..i + 6)?);
        i += 6;
        if h > 23 || m > 59 {
            return None;
        }
        sign * (h * 3600 + m * 60)
    } else {
        return None;
    };
    let fields = (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour <= 23
        && minute <= 59
        && second <= 60;
    if !ok || !fields || i != t.len() {
        return None;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_dates_a_phone_writes() {
        assert_eq!(rfc3339(b"1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(rfc3339(b"2001-01-01T00:00:00Z"), Some(978_307_200));
        assert_eq!(rfc3339(b"2026-09-01T10:00:01.375Z"), Some(1_788_256_801));
        assert_eq!(rfc3339(b"1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(rfc3339(b"0000-01-01T00:00:00Z"), Some(-62_167_219_200));
        assert_eq!(rfc3339(b"9999-12-31T23:59:59Z"), Some(253_402_300_799));
        for bad in [
            &b""[..],
            b"2026-09-01",
            b"2026-09-01T10:00:01",
            b"2026-13-01T10:00:01Z",
            b"2026-09-01T10:00:01.Z",
            b" 2026-09-01T10:00:01Z",
            b"2026-09-01T10:00:01+0100",
        ] {
            assert_eq!(rfc3339(bad), None, "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn offsets_that_cross_a_year_end_are_out_of_range() {
        let doc = |d: &str| format!("<plist><array><date>{d}</date></array></plist>");
        for (d, ok) in [
            ("9999-12-31T22:30:00-01:00", true),
            ("9999-12-31T23:30:00-01:00", false),
            ("0000-01-01T01:30:00+01:00", true),
            ("0000-01-01T00:30:00+01:00", false),
        ] {
            let want = if ok {
                Ok(())
            } else {
                Err(RawError::DateOutOfRange)
            };
            // Windows cannot hold year 0, so there the early dates are out of range too.
            if d.starts_with("0000")
                && UNIX_EPOCH
                    .checked_sub(Duration::from_secs(FIRST_XML_SECOND + 1))
                    .is_none()
            {
                continue;
            }
            assert_eq!(check(doc(d).as_bytes()), want, "{d}");
        }
    }

    #[test]
    fn date_text_it_cannot_read_is_refused() {
        for body in [
            "<date>&#50;026-09-01T10:00:01Z</date>",
            "<date><!-- x -->2026-09-01T10:00:01Z</date>",
            "<p:date>9999-12-31T23:30:00-01:00 </p:date>",
        ] {
            assert!(check(body.as_bytes()).is_err(), "{body}");
        }
        assert_eq!(check(b"<date/><dates>x</dates>"), Ok(()));
    }
}
