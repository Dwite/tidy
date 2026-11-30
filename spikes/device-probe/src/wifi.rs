//! iOS 17+ RemotePairing path.
//!
//! 1. `wifi-pair` (once): create an RPPairing host record on the phone and
//!    keep its keys in a local pairing file.
//! 2. `wifi-read`: find `_remotepairing._tcp` over Bonjour, pair-verify with
//!    that file, ask the phone for a tunnel listener, run TLS-PSK + CDTunnel,
//!    put a userspace TCP stack (jktcp) on the tunnel, do the RSD handshake,
//!    then open `com.apple.springboardservices.shim.remote`.

use std::{
    future::Future,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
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

use crate::{Target, output::ms, usb};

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
        .map_err(|e| anyhow!("{name}: {e}"))?;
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
            let mut client = service.into_client(HOST_NAME)?;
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
                .context("RPPairing pair-setup over Wi-Fi")?;
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    rpf.write_to_file(&path).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    println!(
        "paired as {HOST_NAME:?}; pairing file saved to {}",
        path.display()
    );
    Ok(())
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
