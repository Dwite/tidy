//! Files under `out/` and small formatting helpers.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, anyhow};

/// `spikes/device-probe/out/`, independent of the current directory. Git-ignored.
pub fn out_dir() -> anyhow::Result<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("out");
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    Ok(dir)
}

pub fn timestamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

/// Keeps the first and last 4 characters so two devices stay distinguishable.
pub fn redact_udid(udid: &str) -> String {
    if udid.len() <= 8 {
        return "****".into();
    }
    format!("{}…{}", &udid[..4], &udid[udid.len() - 4..])
}

/// Longest device error text the probe prints.
const MAX_ERROR_CHARS: usize = 200;

/// Wraps a device or transport error so that it is safe to print: bundle
/// ids and UDIDs removed, at most 200 characters.
pub fn scrub(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow!(scrub_text(&e.to_string()))
}

pub fn scrub_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut token = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
            token.push(c);
            continue;
        }
        out.push_str(redact_token(&token));
        token.clear();
        out.push(c);
    }
    out.pop();
    match out.char_indices().nth(MAX_ERROR_CHARS) {
        Some((cut, _)) => format!("{}…", &out[..cut]),
        None => out,
    }
}

fn redact_token(token: &str) -> &str {
    let dotted_parts = token
        .trim_matches('.')
        .split('.')
        .filter(|p| !p.is_empty())
        .count();
    let hex_digits = token.chars().filter(char::is_ascii_hexdigit).count();
    let all_hex = token.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    let has_letter = token.chars().any(|c| c.is_ascii_alphabetic());
    if dotted_parts >= 3 && has_letter {
        "<bundle-id>"
    } else if all_hex && hex_digits >= 20 {
        "<udid>"
    } else {
        token
    }
}

pub fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

/// Width and height from the PNG IHDR chunk.
pub fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[..8] != SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((w, h))
}

pub fn describe_png(bytes: &[u8]) -> String {
    match png_size(bytes) {
        Some((w, h)) => format!("{} bytes, {w}x{h} PNG", bytes.len()),
        None => format!("{} bytes, not a PNG", bytes.len()),
    }
}

/// Writes the icon state as binary and XML plists and returns both paths.
pub fn save_icon_state(state: &plist::Value, tag: &str) -> anyhow::Result<(PathBuf, PathBuf)> {
    let dir = out_dir()?;
    let stem = format!("{}{tag}", timestamp());
    let bin = dir.join(format!("{stem}.plist"));
    let xml = dir.join(format!("{stem}.xml.plist"));
    state.to_file_binary(&bin).context("write binary plist")?;
    state.to_file_xml(&xml).context("write XML plist")?;
    Ok((bin, xml))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_removes_bundle_ids_and_udids() {
        let text = "no icon for com.example.Secret-App (udid 00008110-001A2B3C4D5E6F70) via x.y";
        assert_eq!(
            scrub_text(text),
            "no icon for <bundle-id> (udid <udid>) via x.y"
        );
    }

    #[test]
    fn scrub_keeps_plain_text_and_truncates() {
        assert_eq!(scrub_text("Pair verify failed."), "Pair verify failed.");
        assert_eq!(scrub_text("iOS 17.4.1 (21E236)"), "iOS 17.4.1 (21E236)");
        let long = "a ".repeat(300);
        let scrubbed = scrub_text(&long);
        assert_eq!(scrubbed.chars().count(), MAX_ERROR_CHARS + 1);
        assert!(scrubbed.ends_with('…'));
    }
}
