//! Read-only device spike for tidy.
//!
//! Proves that the `idevice` crate can reach a real iPhone from macOS:
//! usbmuxd discovery, lockdown, SpringBoard services, and the iOS 17+
//! RemotePairing tunnel. Nothing in this crate sends `setIconState` or any
//! other home-screen write; the only state it creates on the phone is the
//! RemotePairing host record from `wifi-pair`, the same kind of record that
//! tapping "Trust" creates.

mod output;
mod summary;
mod usb;
mod wifi;

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "device-probe",
    about = "Read-only iPhone probe built on the idevice crate"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Via {
    /// Prefer a USB entry, fall back to a network entry.
    Any,
    Usb,
    /// A usbmuxd network entry (Finder "Show this iPhone when on Wi-Fi").
    Network,
}

#[derive(clap::Args, Clone)]
pub struct Target {
    /// Full UDID or a unique suffix of it (see `list --show-udid`).
    #[arg(long)]
    udid: Option<String>,
    /// Which usbmuxd entry to use when the device shows up more than once.
    #[arg(long, value_enum, default_value_t = Via::Any)]
    via: Via,
}

#[derive(Subcommand)]
enum Command {
    /// List devices known to usbmuxd (USB and network).
    List {
        /// Print full UDIDs instead of redacted ones.
        #[arg(long)]
        show_udid: bool,
    },
    /// Read the Home Screen icon state over usbmuxd + lockdown.
    Read {
        #[command(flatten)]
        target: Target,
        /// `formatVersion` sent with getIconState (for example 2).
        #[arg(long)]
        format_version: Option<String>,
    },
    /// Fetch icon PNGs for the given bundle ids.
    Icons {
        #[command(flatten)]
        target: Target,
        #[arg(required = true)]
        bundle_ids: Vec<String>,
    },
    /// Save the Home Screen wallpaper preview PNG.
    Wallpaper {
        #[command(flatten)]
        target: Target,
    },
    /// One-time RemotePairing setup that `wifi-read` needs.
    WifiPair {
        #[command(flatten)]
        target: Target,
        /// `usb`: promptless, over the already trusted USB lockdown link.
        /// `wifi`: over `_remotepairing._tcp`, asks for the PIN shown on the phone.
        #[arg(long, value_enum, default_value_t = wifi::PairTransport::Usb)]
        transport: wifi::PairTransport,
        /// RPPairing keys. Default: ~/Library/Application Support/tidy/device-probe/rp_pairing_file.plist
        #[arg(long)]
        pairing_file: Option<PathBuf>,
        #[command(flatten)]
        discovery: wifi::Discovery,
    },
    /// Same as `read`, over the iOS 17+ RemotePairing TLS-PSK tunnel and RSD.
    WifiRead {
        /// RPPairing keys. Default: ~/Library/Application Support/tidy/device-probe/rp_pairing_file.plist
        #[arg(long)]
        pairing_file: Option<PathBuf>,
        #[command(flatten)]
        discovery: wifi::Discovery,
        #[arg(long)]
        format_version: Option<String>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::List { show_udid } => usb::list(show_udid).await,
        Command::Read {
            target,
            format_version,
        } => usb::read(&target, format_version.as_deref()).await,
        Command::Icons { target, bundle_ids } => usb::icons(&target, &bundle_ids).await,
        Command::Wallpaper { target } => usb::wallpaper(&target).await,
        Command::WifiPair {
            target,
            transport,
            pairing_file,
            discovery,
        } => wifi::pair(&target, transport, pairing_file, &discovery).await,
        Command::WifiRead {
            pairing_file,
            discovery,
            format_version,
        } => wifi::read(pairing_file, &discovery, format_version.as_deref()).await,
    }
}

#[cfg(test)]
mod tests {
    /// The spike is read-only: no module may call `set_icon_state*`.
    #[test]
    fn never_calls_set_icon_state() {
        for src in [
            include_str!("usb.rs"),
            include_str!("wifi.rs"),
            include_str!("summary.rs"),
            include_str!("output.rs"),
        ] {
            assert!(!src.contains(".set_icon_state"));
        }
    }
}
