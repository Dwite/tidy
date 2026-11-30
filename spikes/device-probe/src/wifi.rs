//! iOS 17+ RemotePairing path.
//!
//! 1. `wifi-pair` (once): create an RPPairing host record on the phone and
//!    keep its keys in a local pairing file.
//! 2. `wifi-read`: find `_remotepairing._tcp` over Bonjour, pair-verify with
//!    that file, ask the phone for a tunnel listener, run TLS-PSK + CDTunnel,
//!    put a userspace TCP stack (jktcp) on the tunnel, do the RSD handshake,
//!    then open `com.apple.springboardservices.shim.remote`.

use std::{
    fs::{DirBuilder, OpenOptions},
    future::Future,
    io::Write,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow, bail};
use clap::ValueEnum;
use idevice::{
    IdeviceService, RsdService,
    remote_pairing::{
        RemotePairingClient, RemotePairingLockdownService, RpPairingFile, RpPairingSocket,
        connect_tls_psk_tunnel_native,
    },
    rsd::RsdHandshake,
    springboardservices::SpringBoardServicesClient,
    tcp::adapter::Adapter,
};
use tokio::net::TcpStream;

use crate::{
    Target,
    output::{ms, scrub},
    usb,
};

/// Name this Mac uses in the phone's RemotePairing host list.
const HOST_NAME: &str = "tidy-device-probe";
const SERVICE_TYPE: &str = "_remotepairing._tcp.local.";
const STEP_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum PairTransport {
    Usb,
    Wifi,
}

#[derive(clap::Args, Clone)]
pub struct Discovery {
    /// Skip Bonjour and connect to this `_remotepairing._tcp` address (ip:port).
    #[arg(long)]
    addr: Option<SocketAddr>,
    /// How long to browse for `_remotepairing._tcp`.
    #[arg(long, default_value_t = 5)]
    browse_secs: u64,
}

fn default_pairing_file() -> anyhow::Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow!("HOME is not set"))?;
    Ok(PathBuf::from(home)
        .join("Library/Application Support/tidy/device-probe/rp_pairing_file.plist"))
}

async fn step<T, E: std::fmt::Display>(
    name: &str,
    fut: impl Future<Output = Result<T, E>>,
) -> anyhow::Result<T> {
    let t = Instant::now();
    let out = tokio::time::timeout(STEP_TIMEOUT, fut)
        .await
        .map_err(|_| anyhow!("{name}: timed out after {STEP_TIMEOUT:?}"))?
        .map_err(|e| scrub(e).context(name.to_string()))?;
    println!("{name}: {}", ms(t.elapsed()));
    Ok(out)
}

pub async fn pair(
    target: &Target,
    transport: PairTransport,
    pairing_file: Option<PathBuf>,
    discovery: &Discovery,
) -> anyhow::Result<()> {
    let path = pairing_file.map_or_else(default_pairing_file, Ok)?;
    let mut rpf = RpPairingFile::generate(HOST_NAME);
    match transport {
        PairTransport::Usb => {
            let (_, provider) = usb::select(target).await?;
            let service = step(
                "start com.apple.dt.remotepairingdeviced.lockdown",
                RemotePairingLockdownService::connect(&provider),
            )
            .await?;
            let mut client = service.into_client(HOST_NAME).map_err(scrub)?;
            // The USB link is already trusted, so the phone shows no PIN.
            step(
                "RPPairing pair-setup over USB",
                client.connect(&mut rpf, async || "000000".to_string()),
            )
            .await?;
        }
        PairTransport::Wifi => {
            let addrs = candidates(discovery).await?;
            let addr = addrs[0];
            let stream = step("tcp connect", TcpStream::connect(addr)).await?;
            let mut client = RemotePairingClient::new(RpPairingSocket::new(stream), HOST_NAME);
            println!("the phone may show a PIN; type it here and press Enter");
            client
                .connect(&mut rpf, async || {
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line).ok();
                    line.trim().to_string()
                })
                .await
                .map_err(scrub)
                .context("RPPairing pair-setup over Wi-Fi")?;
        }
    }
    write_private(&path, &rpf.to_bytes())
        .with_context(|| format!("write pairing file {}", path.display()))?;
    println!(
        "paired as {HOST_NAME:?}; pairing file saved to {}",
        path.display()
    );
    Ok(())
}

/// Writes the pairing keys so that no other user can read them at any
/// point: the parent directory is created `0700` and the file is opened
/// `0600` before the first byte goes in. `mode` only applies when the file is
/// new, so an existing file is narrowed to `0600` before it is written.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut dir = DirBuilder::new();
    dir.recursive(true);
    let mut file = OpenOptions::new();
    file.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        dir.mode(0o700);
        file.mode(0o600);
    }
    if let Some(parent) = path.parent() {
        dir.create(parent)?;
    }
    let mut file = file.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()
}

/// `--addr`, or every IPv4 `_remotepairing._tcp` endpoint seen while browsing.
async fn candidates(discovery: &Discovery) -> anyhow::Result<Vec<SocketAddr>> {
    if let Some(addr) = discovery.addr {
        return Ok(vec![addr]);
    }
    let t = Instant::now();
    let mdns = mdns_sd::ServiceDaemon::new().context("start mDNS daemon")?;
    let rx = mdns.browse(SERVICE_TYPE).context("browse")?;
    let mut deadline = Instant::now() + Duration::from_secs(discovery.browse_secs);
    let mut found: Vec<SocketAddr> = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(Ok(event)) = tokio::time::timeout(left, rx.recv_async()).await else {
            break;
        };
        if let mdns_sd::ServiceEvent::ServiceResolved(svc) = event {
            for ip in svc.get_addresses_v4() {
                let addr = SocketAddr::new(IpAddr::V4(ip), svc.get_port());
                if !found.contains(&addr) {
                    found.push(addr);
                }
            }
            // Give other devices a short grace period, then stop.
            if !found.is_empty() {
                deadline = deadline.min(Instant::now() + Duration::from_millis(500));
            }
        }
    }
    let _ = mdns.shutdown();
    println!(
        "bonjour {SERVICE_TYPE}: {} endpoint(s) in {}",
        found.len(),
        ms(t.elapsed())
    );
    if found.is_empty() {
        bail!(
            "no {SERVICE_TYPE} service found. Put the iPhone on the same Wi-Fi as this Mac, \
             unlock it, or pass --addr ip:port"
        );
    }
    Ok(found)
}

pub async fn read(
    pairing_file: Option<PathBuf>,
    discovery: &Discovery,
    format_version: Option<&str>,
) -> anyhow::Result<()> {
    let path = pairing_file.map_or_else(default_pairing_file, Ok)?;
    let mut rpf = RpPairingFile::read_from_file(&path)
        .await
        .map_err(scrub)
        .with_context(|| {
            format!(
                "read {} (run `device-probe wifi-pair` first)",
                path.display()
            )
        })?;
    let total = Instant::now();

    // Bonjour can return the Mac itself or other Apple devices: take the
    // first endpoint that accepts our pairing record.
    let mut last_err = None;
    for addr in candidates(discovery).await? {
        match read_from(addr, &mut rpf, format_version).await {
            Ok(()) => {
                println!("wifi-read total: {}", ms(total.elapsed()));
                return Ok(());
            }
            Err(e) => {
                println!("endpoint {}: {e:#}", redact_ip(addr));
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("no endpoint")))
}

fn redact_ip(addr: SocketAddr) -> String {
    match addr.ip() {
        IpAddr::V4(v4) => format!("x.x.x.{}:{}", v4.octets()[3], addr.port()),
        IpAddr::V6(_) => format!("[v6]:{}", addr.port()),
    }
}

async fn read_from(
    addr: SocketAddr,
    rpf: &mut RpPairingFile,
    format_version: Option<&str>,
) -> anyhow::Result<()> {
    println!("endpoint {}", redact_ip(addr));
    let stream = step("tcp connect (control)", TcpStream::connect(addr)).await?;
    let mut rpc = RemotePairingClient::new(RpPairingSocket::new(stream), HOST_NAME);
    step("RPPairing handshake", rpc.attempt_pair_verify()).await?;
    // No fallback to pair-setup here: wifi-read must never prompt or pair.
    step("pair-verify", rpc.validate_pairing(rpf)).await?;

    let port = step("createListener", rpc.create_tcp_listener()).await?;
    let tunnel_tcp = step(
        "tcp connect (tunnel)",
        TcpStream::connect(SocketAddr::new(addr.ip(), port)),
    )
    .await?;
    let tunnel = step(
        "TLS-PSK + CDTunnel handshake",
        connect_tls_psk_tunnel_native(tunnel_tcp, rpc.encryption_key()),
    )
    .await?;
    println!(
        "tunnel: mtu {}, rsd port {}",
        tunnel.info.mtu, tunnel.info.server_rsd_port
    );
    let client_ip: IpAddr = tunnel.info.client_address.parse()?;
    let server_ip: IpAddr = tunnel.info.server_address.parse()?;
    let rsd_port = tunnel.info.server_rsd_port;

    let mut handle =
        Adapter::new(Box::new(tunnel.into_inner()), client_ip, server_ip).to_async_handle();
    let rsd_stream = step("tcp-in-tunnel connect (RSD)", handle.connect(rsd_port)).await?;
    let mut rsd = step("RSD handshake", RsdHandshake::new(rsd_stream)).await?;
    let shim = SpringBoardServicesClient::rsd_service_name().to_string();
    println!(
        "RSD: {} services; {shim} {}",
        rsd.services.len(),
        if rsd.services.contains_key(&shim) {
            "present"
        } else {
            "MISSING"
        }
    );
    let mut sb: SpringBoardServicesClient =
        step("connect springboardservices shim", rsd.connect(&mut handle)).await?;
    usb::read_with(&mut sb, format_version, "-wifi").await?;
    // Keep the control channel open until the tunnel work is done.
    drop(rpc);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn pairing_file_is_private_when_new_and_when_replaced() {
        let root = std::env::temp_dir().join(format!(
            "device-probe-test-{}-{}",
            std::process::id(),
            chrono::Local::now()
                .timestamp_nanos_opt()
                .unwrap_or_default()
        ));
        let dir = root.join("nested/keys");
        let path = dir.join("rp_pairing_file.plist");

        write_private(&path, b"first").unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&path), 0o600);

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"second").unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), b"second");

        std::fs::remove_dir_all(&root).unwrap();
    }
}
