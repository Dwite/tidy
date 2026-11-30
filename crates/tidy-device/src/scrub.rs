//! Error text that is safe to log: no UDID, no bundle id, at most 200 characters.
//!
//! Device and transport errors can quote what the phone sent. A bundle id names an app the user has, and a
//! UDID names the phone. The patterns follow the device-probe spike.

use std::borrow::Cow;

use tidy_core::Detail;

const MAX_CHARS: usize = 200;

/// First label of a reverse-DNS name that has only one dot (`com.example`).
const TLD_LIKE: &[&str] = &["com", "net", "org", "io", "dev", "app", "co", "me"];

/// A hex run with at least this many digits is a UDID, however it is joined.
const MIN_UDID_HEX_DIGITS: usize = 20;

/// Scrubbed text in a [`Detail`], which neither `Display` nor `Debug` prints. The scrub is a second line of
/// defence for a diagnostic that reveals it.
pub(crate) fn detail(text: &str) -> Detail {
    Detail::new(scrub(text))
}

pub(crate) fn scrub(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut token = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
            token.push(c);
            continue;
        }
        out.push_str(&redact_token(&token));
        token.clear();
        out.push(c);
    }
    out.pop();
    match out.char_indices().nth(MAX_CHARS) {
        Some((cut, _)) => format!("{}…", &out[..cut]),
        None => out,
    }
}

fn redact_token(token: &str) -> Cow<'_, str> {
    let parts: Vec<&str> = token
        .trim_matches('.')
        .split('.')
        .filter(|p| !p.is_empty())
        .collect();
    let has_letter = |s: &str| s.chars().any(|c| c.is_ascii_alphabetic());
    let is_bundle_id = (parts.len() >= 3 && has_letter(token))
        || (parts.len() == 2
            && parts.iter().all(|p| has_letter(p))
            && TLD_LIKE.iter().any(|t| parts[0].eq_ignore_ascii_case(t)));
    if is_bundle_id {
        return Cow::Borrowed("<bundle-id>");
    }
    if !token.chars().any(|c| c.is_ascii_hexdigit()) {
        return Cow::Borrowed(token);
    }
    let redacted: Vec<String> = token.split(['.', '_']).map(redact_hex_runs).collect();
    let mut out = String::with_capacity(token.len());
    let mut pieces = redacted.into_iter();
    out.push_str(&pieces.next().unwrap_or_default());
    for (sep, piece) in token.chars().filter(|c| matches!(c, '.' | '_')).zip(pieces) {
        out.push(sep);
        out.push_str(&piece);
    }
    if out == token {
        Cow::Borrowed(token)
    } else {
        Cow::Owned(out)
    }
}

/// Replaces each run of dash-joined hex groups that holds enough digits.
fn redact_hex_runs(segment: &str) -> String {
    fn flush(out: &mut Vec<String>, run: &mut Vec<&str>) {
        let digits: usize = run.iter().map(|g| g.len()).sum();
        if digits >= MIN_UDID_HEX_DIGITS {
            out.push("<udid>".into());
        } else {
            out.extend(run.iter().map(|g| (*g).to_owned()));
        }
        run.clear();
    }
    let mut out: Vec<String> = Vec::new();
    let mut run: Vec<&str> = Vec::new();
    for group in segment.split('-') {
        if !group.is_empty() && group.chars().all(|c| c.is_ascii_hexdigit()) {
            run.push(group);
        } else {
            flush(&mut out, &mut run);
            out.push(group.to_owned());
        }
    }
    flush(&mut out, &mut run);
    out.join("-")
}

#[cfg(test)]
mod tests {
    use super::scrub;

    #[test]
    fn bundle_ids_and_udids_are_replaced() {
        assert_eq!(
            scrub("no app com.example.notes found"),
            "no app <bundle-id> found"
        );
        assert_eq!(scrub("no app com.example"), "no app <bundle-id>");
        assert_eq!(
            scrub("device 00008110-001A2B3C4D5E6F70 gone"),
            "device <udid> gone"
        );
        assert_eq!(scrub("device-00008110-001A2B3C4D5E6F70."), "device-<udid>.");
    }

    #[test]
    fn plain_text_and_short_hex_survive() {
        assert_eq!(scrub("device socket io failed"), "device socket io failed");
        assert_eq!(scrub("code 0xdead beef"), "code 0xdead beef");
        assert_eq!(scrub("InvalidService"), "InvalidService");
    }

    #[test]
    fn long_text_is_cut() {
        let s = scrub(&"word ".repeat(100));
        assert_eq!(s.chars().count(), 201);
        assert!(s.ends_with('…'));
    }
}
