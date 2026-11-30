//! Files under `out/` and small formatting helpers.

use std::{
    borrow::Cow,
    ffi::OsString,
    fs::{DirBuilder, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, anyhow};

/// `spikes/device-probe/out/`, independent of the current directory. Git-ignored.
pub fn out_dir() -> anyhow::Result<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("out");
    create_private_dir(&dir).with_context(|| format!("create {}", dir.display()))?;
    Ok(dir)
}

/// Creates `path` and any missing parents, each `0700`. An existing
/// directory keeps its mode.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut dir = DirBuilder::new();
    dir.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.create(path)
}

/// Writes `bytes` to `path` so that no other user can read them at any
/// point, and so that a failed write leaves an existing `path` untouched.
///
/// The parent directory is created `0700`. The bytes go to a temp file in
/// the same directory, opened `0600` before the first byte is written, then
/// synced and renamed over `path`. `mode` only applies when a file is new, so
/// a stale temp file from an earlier failure is narrowed to `0600` first.
/// Such a stale file keeps its `0600` mode and the next write reuses it.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_private_dir(parent)?;
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let mut tmp_name = OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);

    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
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
        out.push_str(&redact_token(&token));
        token.clear();
        out.push(c);
    }
    out.pop();
    match out.char_indices().nth(MAX_ERROR_CHARS) {
        Some((cut, _)) => format!("{}…", &out[..cut]),
        None => out,
    }
}

/// First label of a reverse-DNS name that has only one dot (`com.example`).
const TLD_LIKE: &[&str] = &["com", "net", "org", "io", "dev", "app", "co", "me"];

/// A hex run with at least this many digits is a UDID, however it is joined.
const MIN_UDID_HEX_DIGITS: usize = 20;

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
    let redacted = token
        .split(['.', '_'])
        .map(redact_hex_runs)
        .collect::<Vec<_>>();
    // `split` drops the separators; put them back from the original token.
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
/// UDIDs are `00008110-001A2B3C4D5E6F70`; a run may touch other text
/// (`device-00008110-001A2B3C4D5E6F70`) and still be replaced.
fn redact_hex_runs(segment: &str) -> String {
    fn flush(out: &mut Vec<String>, run: &mut Vec<&str>) {
        let digits: usize = run.iter().map(|g| g.len()).sum();
        if digits >= MIN_UDID_HEX_DIGITS {
            out.push("<udid>".into());
        } else {
            out.extend(run.iter().map(|g| g.to_string()));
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
            out.push(group.to_string());
        }
    }
    flush(&mut out, &mut run);
    out.join("-")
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
    let mut bytes = Vec::new();
    state
        .to_writer_binary(&mut bytes)
        .context("encode binary plist")?;
    write_private(&bin, &bytes).context("write binary plist")?;
    bytes.clear();
    state
        .to_writer_xml(&mut bytes)
        .context("encode XML plist")?;
    write_private(&xml, &bytes).context("write XML plist")?;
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

    #[test]
    fn scrub_removes_one_dot_reverse_dns_names() {
        assert_eq!(
            scrub_text("no icon for com.Secret"),
            "no icon for <bundle-id>"
        );
        for id in [
            "net.foo",
            "org.x1",
            "io.app_name",
            "dev.my-app",
            "app.Foo",
            "co.x",
            "me.y",
            "COM.Foo",
        ] {
            assert_eq!(scrub_text(&format!("bad {id}")), "bad <bundle-id>", "{id}");
        }
        // One dot, but not a reverse-DNS shape.
        for keep in [
            "example.com",
            "x.y",
            "e.g",
            "com.1",
            "1.com",
            "v1.2",
            "file.rs",
            "17.4",
        ] {
            assert_eq!(
                scrub_text(&format!("see {keep}")),
                format!("see {keep}"),
                "{keep}"
            );
        }
        assert_eq!(scrub_text("iOS 17.4.1 (21E236)"), "iOS 17.4.1 (21E236)");
    }

    #[test]
    fn scrub_removes_hex_runs_next_to_punctuation() {
        let udid = "00008110-001A2B3C4D5E6F70";
        for text in [
            format!("udid={udid}"),
            format!("device-{udid}"),
            format!("[{udid}]"),
            format!("udid_{udid}"),
            format!("x.{udid}"),
            "id:00008110001A2B3C4D5E6F70.".to_string(),
        ] {
            let scrubbed = scrub_text(&text);
            assert!(scrubbed.contains("<udid>"), "{text} -> {scrubbed}");
            assert!(!scrubbed.contains("001A2B3C"), "{text} -> {scrubbed}");
        }
        assert_eq!(
            scrub_text("device-00008110-001A2B3C4D5E6F70"),
            "device-<udid>"
        );
        // Short hex stays.
        assert_eq!(
            scrub_text("build 21E236 deadbeef-cafe"),
            "build 21E236 deadbeef-cafe"
        );
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn scratch(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "device-probe-{tag}-{}-{}",
            std::process::id(),
            chrono::Local::now()
                .timestamp_nanos_opt()
                .unwrap_or_default()
        ))
    }

    #[cfg(unix)]
    #[test]
    fn written_file_is_0600_and_created_dirs_are_0700() {
        use std::os::unix::fs::PermissionsExt;

        let root = scratch("private");
        let dir = root.join("nested/keys");
        let path = dir.join("file.bin");

        write_private(&path, b"first").unwrap();
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&root.join("nested")), 0o700);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&path), 0o600);

        // An existing wider file is replaced by a 0600 one.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"second").unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), b"second");

        let dirs_only = root.join("a/b");
        create_private_dir(&dirs_only).unwrap();
        assert_eq!(mode(&root.join("a")), 0o700);
        assert_eq!(mode(&dirs_only), 0o700);

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn failed_write_keeps_the_existing_file() {
        let root = scratch("atomic");
        let path = root.join("rp_pairing_file.plist");
        write_private(&path, b"working record").unwrap();

        // A directory in the temp file's place makes the write fail early.
        std::fs::create_dir(root.join(".rp_pairing_file.plist.tmp")).unwrap();
        assert!(write_private(&path, b"new record").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"working record");

        std::fs::remove_dir_all(&root).unwrap();
    }
}
