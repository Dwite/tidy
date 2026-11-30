//! usbmuxd path: device discovery, lockdown, SpringBoard services.
//!
//! usbmuxd also lists devices it reaches over Wi-Fi (Finder's "Show this
//! iPhone when on Wi-Fi"); `--via network` uses those entries.

use std::time::Instant;

use anyhow::{Context, bail};
use idevice::{
    IdeviceService,
    lockdown::LockdownClient,
    provider::{IdeviceProvider, UsbmuxdProvider},
    springboardservices::SpringBoardServicesClient,
    usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdDevice},
};

use crate::{
    Target, Via,
    output::{
        create_private_dir, describe_png, ms, out_dir, redact_udid, save_icon_state, scrub,
        scrub_text, timestamp, write_private,
    },
    summary::Summary,
};

const LABEL: &str = "tidy-device-probe";

async fn devices() -> anyhow::Result<(UsbmuxdAddr, Vec<UsbmuxdDevice>)> {
    let addr = UsbmuxdAddr::from_env_var().context("parse USBMUXD_SOCKET_ADDRESS")?;
    let mut mux = addr
        .connect(0)
        .await
        .map_err(scrub)
        .context("connect to usbmuxd (/var/run/usbmuxd)")?;
    let devices = mux
        .get_devices()
        .await
        .map_err(scrub)
        .context("usbmuxd ListDevices")?;
    Ok((addr, devices))
}

fn connection_label(c: &Connection) -> String {
    match c {
        Connection::Usb => "USB".into(),
        // The IP is a private LAN address; print only the family.
        Connection::Network(ip) if ip.is_ipv4() => "Network (IPv4)".into(),
        Connection::Network(_) => "Network (IPv6)".into(),
        Connection::Unknown(s) => format!("Unknown ({})", scrub_text(s)),
    }
}

/// Picks one usbmuxd entry for `target` and returns a provider for it.
pub async fn select(target: &Target) -> anyhow::Result<(UsbmuxdDevice, UsbmuxdProvider)> {
    let (addr, all) = devices().await?;
    let candidates: Vec<UsbmuxdDevice> = all
        .into_iter()
        .filter(|d| match &target.udid {
            Some(u) => d.udid == *u || d.udid.ends_with(u.as_str()),
            None => true,
        })
        .filter(|d| match target.via {
            Via::Any => true,
            Via::Usb => d.connection_type == Connection::Usb,
            Via::Network => matches!(d.connection_type, Connection::Network(_)),
        })
        .collect();
    let device = match <[UsbmuxdDevice; 1]>::try_from(one_entry_per_udid(candidates)) {
        Ok([device]) => device,
        Err(none) if none.is_empty() => bail!(
            "no matching device in usbmuxd. Connect the iPhone by USB, unlock it, and tap Trust. \
             Run `device-probe list` to see what usbmuxd reports."
        ),
        Err(many) => bail!(
            "{} devices match; pass --udid (see `device-probe list --show-udid`)",
            many.len()
        ),
    };
    let provider = device.to_provider(addr, LABEL);
    println!(
        "device: {} via {}",
        redact_udid(&device.udid),
        connection_label(&device.connection_type)
    );
    Ok((device, provider))
}

/// Keeps one entry per UDID, the USB one when there is one: USB is faster
/// and does not depend on Wi-Fi sync settings.
fn one_entry_per_udid(mut entries: Vec<UsbmuxdDevice>) -> Vec<UsbmuxdDevice> {
    entries.sort_by_key(|d| d.connection_type != Connection::Usb);
    let mut seen = std::collections::HashSet::new();
    entries.retain(|d| seen.insert(d.udid.clone()));
    entries
}

pub async fn list(show_udid: bool) -> anyhow::Result<()> {
    let t = Instant::now();
    let (addr, devices) = devices().await?;
    println!(
        "usbmuxd: {} entr(ies) in {}",
        devices.len(),
        ms(t.elapsed())
    );
    if devices.is_empty() {
        println!(
            "no device found. Connect the iPhone by USB, unlock it, and tap Trust on the phone."
        );
        return Ok(());
    }
    for d in devices {
        let udid = if show_udid {
            d.udid.clone()
        } else {
            redact_udid(&d.udid)
        };
        println!(
            "- udid {udid}  mux id {}  connection {}",
            d.device_id,
            connection_label(&d.connection_type)
        );
        let provider = d.to_provider(addr.clone(), LABEL);
        match lockdown_info(&provider).await {
            Ok(info) => println!("  {info}"),
            Err(e) => println!("  lockdown: {}", scrub_text(&format!("{e:#}"))),
        }
    }
    Ok(())
}

/// iOS version, build and model. Needs a pairing record for the session;
/// without one, only the unauthenticated values come back. The device name
/// is personal data, so the probe never asks for it.
async fn lockdown_info(provider: &UsbmuxdProvider) -> anyhow::Result<String> {
    let t = Instant::now();
    let mut lockdown = LockdownClient::connect(provider)
        .await
        .map_err(scrub)
        .context("connect lockdown")?;
    let session = match provider.get_pairing_file().await {
        Ok(pf) => match lockdown.start_session(&pf).await {
            Ok(_) => "session ok".to_string(),
            Err(e) => format!("session failed: {}", scrub_text(&e.to_string())),
        },
        Err(e) => format!(
            "no pair record ({}); unlock the phone and tap Trust",
            scrub_text(&e.to_string())
        ),
    };
    let mut get = async |key: &str| match lockdown.get_value(Some(key), None).await {
        Ok(v) => v
            .as_string()
            .map(str::to_string)
            .unwrap_or_else(|| scrub_text(&format!("{v:?}"))),
        Err(e) => format!("<{}>", scrub_text(&e.to_string())),
    };
    let version = get("ProductVersion").await;
    let build = get("BuildVersion").await;
    let model = get("ProductType").await;
    Ok(format!(
        "iOS {version} ({build})  model {model}  [{session}, {}]",
        ms(t.elapsed())
    ))
}

async fn springboard(
    target: &Target,
) -> anyhow::Result<(SpringBoardServicesClient, std::time::Duration)> {
    let (_, provider) = select(target).await?;
    let t = Instant::now();
    let sb = SpringBoardServicesClient::connect(&provider)
        .await
        .map_err(scrub)
        .context("lockdown session + start com.apple.springboardservices")?;
    let connect = t.elapsed();
    println!(
        "connect (lockdown + session + start service): {}",
        ms(connect)
    );
    Ok((sb, connect))
}

pub async fn read(target: &Target, format_version: Option<&str>) -> anyhow::Result<()> {
    let (mut sb, _) = springboard(target).await?;
    read_with(&mut sb, format_version, "").await
}

/// Shared by the usbmuxd and the RemotePairing paths.
pub async fn read_with(
    sb: &mut SpringBoardServicesClient,
    format_version: Option<&str>,
    tag: &str,
) -> anyhow::Result<()> {
    let t = Instant::now();
    let state = sb
        .get_icon_state(format_version)
        .await
        .map_err(scrub)
        .context("getIconState")?;
    println!(
        "get_icon_state (formatVersion {:?}): {}",
        format_version,
        ms(t.elapsed())
    );
    let (bin, xml) = save_icon_state(&state, tag)?;
    println!("saved {} and {}", bin.display(), xml.display());
    match Summary::of(&state) {
        Ok(s) => s.print(),
        Err(e) => println!("summary unavailable: {e}"),
    }
    Ok(())
}

pub async fn icons(target: &Target, bundle_ids: &[String]) -> anyhow::Result<()> {
    let (mut sb, _) = springboard(target).await?;
    let dir = out_dir()?.join(format!("icons-{}", timestamp()));
    create_private_dir(&dir)?;
    let total = Instant::now();
    for (i, id) in bundle_ids.iter().enumerate() {
        let t = Instant::now();
        match sb.get_icon_pngdata(id.clone()).await {
            Ok(png) => {
                let elapsed = t.elapsed();
                let path = dir.join(format!("{i:03}.png"));
                write_private(&path, &png)?;
                println!(
                    "icon #{i}: {} in {} -> {}",
                    describe_png(&png),
                    ms(elapsed),
                    path.display()
                );
            }
            Err(e) => println!(
                "icon #{i}: error {} after {}",
                scrub_text(&e.to_string()),
                ms(t.elapsed())
            ),
        }
    }
    println!(
        "{} icon request(s) in {}; index of names: argument order",
        bundle_ids.len(),
        ms(total.elapsed())
    );
    Ok(())
}

pub async fn wallpaper(target: &Target) -> anyhow::Result<()> {
    let (mut sb, _) = springboard(target).await?;
    let t = Instant::now();
    let png = sb
        .get_home_screen_wallpaper_preview_pngdata()
        .await
        .map_err(scrub)
        .context("getWallpaperPreviewImage homescreen")?;
    let elapsed = t.elapsed();
    let path = out_dir()?.join(format!("wallpaper-{}.png", timestamp()));
    write_private(&path, &png)?;
    println!(
        "wallpaper: {} in {} -> {}",
        describe_png(&png),
        ms(elapsed),
        path.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use super::*;

    fn entry(udid: &str, connection_type: Connection) -> UsbmuxdDevice {
        UsbmuxdDevice {
            connection_type,
            udid: udid.into(),
            device_id: 0,
        }
    }

    #[test]
    fn one_entry_per_udid_across_the_whole_list() {
        let network = Connection::Network(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let kept = one_entry_per_udid(vec![
            entry("A", network.clone()),
            entry("A", Connection::Usb),
            entry("B", Connection::Usb),
            entry("A", network.clone()),
            entry("C", network),
        ]);
        let shape: Vec<(&str, bool)> = kept
            .iter()
            .map(|d| (d.udid.as_str(), d.connection_type == Connection::Usb))
            .collect();
        assert_eq!(shape, vec![("A", true), ("B", true), ("C", false)]);
    }
}
