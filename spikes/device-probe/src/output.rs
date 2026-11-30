//! Files under `out/` and small formatting helpers.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Context;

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
