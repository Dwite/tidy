//! USB through usbmuxd, with every read capped (G2) and every call under a deadline.
//!
//! tidy speaks usbmuxd (`mux.rs`) and lockdown (`lockdown.rs`) itself, with capped framing. `idevice` is
//! used for two things only: the `Idevice` socket wrapper and its TLS upgrade (`start_session`). Its own
//! usbmuxd and lockdown readers allocate whatever a length field says, so tidy does not call them. Its pair
//! record parser logs the record's parse error through `tracing`, so tidy parses the record itself
//! (`pairing.rs`) into `idevice`'s `PairingFile`. Service traffic goes through `Idevice::send_raw` and `Idevice::read_raw`, framed by
//! `frame.rs`.
//!
//! Deadlines: `Session` puts every `Connector` call under its timeout. Discovery runs under
//! [`DISCOVER_TIMEOUT`].

use std::fmt;
use std::io::ErrorKind;
use std::time::Duration;

use idevice::{Idevice, IdeviceError, pairing_file::PairingFile};
use plist::Dictionary;
use tidy_core::{DeviceError, DeviceInfo, Op, Transport, Udid};

use crate::frame::{read_frame, write_frame};
use crate::lockdown::{self, LockdownRequest};
use crate::mux::{self, MuxAddr, MuxDevice, MuxRequest};
use crate::pairing::pairing_file;
use crate::scrub::detail;
use crate::session::Session;
use crate::wire::{Connector, Service, Wire};

const LABEL: &str = "tidy";

/// Time for discovery: connect to usbmuxd, list, read the reply.
pub const DISCOVER_TIMEOUT: Duration = Duration::from_secs(5);

/// A phone over USB, in the shape the rest of tidy uses (O§8).
pub type IdeviceDevice = Session<UsbConnector>;

/// Opens connections to one phone through usbmuxd.
pub struct UsbConnector {
    mux: MuxAddr,
    device_id: u32,
    udid: Udid,
}

impl fmt::Debug for UsbConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `Udid` prints only its length. The socket path and device id say nothing about the phone.
        f.debug_struct("UsbConnector")
            .field("udid", &self.udid)
            .finish_non_exhaustive()
    }
}

/// One open service connection.
pub struct UsbWire {
    idevice: Idevice,
}

impl Wire for UsbWire {
    async fn send(&mut self, bytes: &[u8]) -> Result<(), DeviceError> {
        self.idevice
            .send_raw(bytes)
            .await
            .map_err(|e| map_error(&e))
    }

    async fn recv(&mut self, len: usize) -> Result<Vec<u8>, DeviceError> {
        self.idevice.read_raw(len).await.map_err(|e| map_error(&e))
    }
}

impl Service {
    fn lockdown_name(self) -> &'static str {
        match self {
            Self::SpringBoard => "com.apple.springboardservices",
            Self::InstallationProxy => "com.apple.mobile.installation_proxy",
        }
    }
}

impl UsbConnector {
    /// A usbmuxd connection turned into a tunnel to `port` on the phone.
    async fn tunnel(&self, port: u16) -> Result<Idevice, DeviceError> {
        let mut socket = self.mux.open().await?;
        let request = MuxRequest::Connect {
            device_id: self.device_id,
            port,
        };
        let reply = mux::exchange(&mut *socket, &request, self.device_id, mux::MAX_REPLY).await?;
        mux::connected(&reply)?;
        Ok(Idevice::new(socket, LABEL))
    }

    async fn pairing(&self) -> Result<PairingFile, DeviceError> {
        let mut socket = self.mux.open().await?;
        let request = MuxRequest::ReadPairRecord(&self.udid);
        let reply = mux::exchange(&mut *socket, &request, self.device_id, mux::MAX_REPLY).await?;
        pairing_file(mux::pair_record(&reply)?)
    }

    /// A lockdown connection with a TLS session, and the pair record that opened it.
    async fn lockdown(&self) -> Result<(UsbWire, PairingFile), DeviceError> {
        let pairing = self.pairing().await?;
        let mut wire = UsbWire {
            idevice: self.tunnel(lockdown::PORT).await?,
        };
        let request = LockdownRequest::StartSession {
            host_id: &pairing.host_id,
            system_buid: &pairing.system_buid,
        };
        lockdown::session_started(&ask(&mut wire, &request).await?)?;
        wire.idevice
            .start_session(&pairing, false)
            .await
            .map_err(|e| map_error(&e))?;
        Ok((wire, pairing))
    }
}

/// One lockdown request and its reply, through the capped framing.
async fn ask(wire: &mut UsbWire, request: &LockdownRequest<'_>) -> Result<Dictionary, DeviceError> {
    write_frame(wire, &request.xml()).await?;
    lockdown::reply(read_frame(wire, lockdown::MAX_REPLY).await?)
}

impl Connector for UsbConnector {
    type Wire = UsbWire;

    async fn connect(&self, service: Service) -> Result<UsbWire, DeviceError> {
        let (mut control, pairing) = self.lockdown().await?;
        let started = ask(
            &mut control,
            &LockdownRequest::StartService(service.lockdown_name()),
        )
        .await?;
        let (port, tls) = lockdown::service(&started)?;
        let mut idevice = self.tunnel(port).await?;
        drop(control);
        if tls {
            idevice
                .start_session(&pairing, false)
                .await
                .map_err(|e| map_error(&e))?;
        }
        Ok(UsbWire { idevice })
    }

    async fn udid(&self) -> Result<Udid, DeviceError> {
        let (mut control, _) = self.lockdown().await?;
        lockdown::udid(&ask(&mut control, &LockdownRequest::GetUdid).await?)
    }
}

impl Session<UsbConnector> {
    /// Every phone usbmuxd lists over USB. Gives up after [`DISCOVER_TIMEOUT`].
    pub async fn discover() -> Result<Vec<DeviceInfo>, DeviceError> {
        let list = list(&MuxAddr::from_env()?, DISCOVER_TIMEOUT).await?;
        Ok(usb_entries(list).iter().map(info_of).collect())
    }

    /// Opens the one phone on USB, or the one with `udid`. With several phones and no `udid` it refuses.
    /// Gives up after [`DISCOVER_TIMEOUT`].
    pub async fn open(udid: Option<&Udid>) -> Result<Self, DeviceError> {
        open_at(MuxAddr::from_env()?, udid, DISCOVER_TIMEOUT).await
    }
}

async fn open_at(
    mux: MuxAddr,
    udid: Option<&Udid>,
    timeout: Duration,
) -> Result<IdeviceDevice, DeviceError> {
    let entry = pick(list(&mux, timeout).await?, udid)?;
    let info = info_of(&entry);
    let connector = UsbConnector {
        mux,
        device_id: entry.device_id,
        udid: entry.udid,
    };
    Ok(Session::new(connector, info))
}

/// The usbmuxd device list, under a deadline that covers connect, request and reply.
async fn list(mux: &MuxAddr, timeout: Duration) -> Result<Vec<MuxDevice>, DeviceError> {
    let run = async {
        let mut socket = mux.open().await?;
        let reply =
            mux::exchange(&mut *socket, &MuxRequest::ListDevices, 0, mux::MAX_REPLY).await?;
        mux::devices(&reply)
    };
    tokio::time::timeout(timeout, run)
        .await
        .map_err(|_| DeviceError::Timeout(Op::Discover))?
}

fn info_of(d: &MuxDevice) -> DeviceInfo {
    DeviceInfo {
        udid: d.udid.clone(),
        transport: Transport::Usb,
    }
}

/// USB entries, one per phone.
fn usb_entries(entries: Vec<MuxDevice>) -> Vec<MuxDevice> {
    let mut seen: Vec<Udid> = Vec::new();
    entries
        .into_iter()
        .filter(|d| d.usb)
        .filter(|d| {
            let fresh = !seen.iter().any(|s| s.same_device(&d.udid));
            seen.push(d.udid.clone());
            fresh
        })
        .collect()
}

/// The entry to open: one USB phone, matching `want` when given.
fn pick(entries: Vec<MuxDevice>, want: Option<&Udid>) -> Result<MuxDevice, DeviceError> {
    let mut usb = usb_entries(entries);
    if let Some(want) = want {
        usb.retain(|d| d.udid.same_device(want));
    }
    match <[MuxDevice; 1]>::try_from(usb) {
        Ok([one]) => Ok(one),
        Err(none) if none.is_empty() => Err(DeviceError::NoDevice),
        Err(many) => Err(DeviceError::Ambiguous(many.len())),
    }
}

/// Maps a socket error. A closed connection is `Gone`; the rest keep only the error kind.
pub(crate) fn map_io(e: &std::io::Error) -> DeviceError {
    match e.kind() {
        ErrorKind::UnexpectedEof
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe => DeviceError::Gone,
        kind => DeviceError::Transport(detail(&kind.to_string())),
    }
}

/// Maps an `idevice` error. Pairing and disconnect cases get their own variants.
fn map_error(e: &IdeviceError) -> DeviceError {
    match e {
        IdeviceError::Socket(io) => map_io(io),
        IdeviceError::DeviceNotFound | IdeviceError::NoEstablishedConnection => DeviceError::Gone,
        IdeviceError::InvalidHostID => DeviceError::PairingLost,
        _ => DeviceError::Transport(detail(&e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(udid: &str, usb: bool) -> MuxDevice {
        MuxDevice {
            device_id: 1,
            udid: Udid::parse(udid).unwrap(),
            usb,
        }
    }

    const A: &str = "00000001-0000000000000001";
    const B: &str = "00000002-0000000000000002";

    #[test]
    fn network_entries_are_ignored() {
        let got = pick(vec![entry(A, false), entry(B, true)], None).unwrap();
        assert_eq!(got.udid.as_str(), B);
        assert_eq!(
            pick(vec![entry(A, false)], None).unwrap_err(),
            DeviceError::NoDevice
        );
    }

    #[test]
    fn two_usb_phones_without_a_udid_are_refused() {
        let both = vec![entry(A, true), entry(B, true)];
        assert_eq!(
            pick(both.clone(), None).unwrap_err(),
            DeviceError::Ambiguous(2)
        );
        let want = Udid::parse(B).unwrap();
        assert_eq!(pick(both, Some(&want)).unwrap().udid.as_str(), B);
    }

    #[test]
    fn a_requested_udid_must_match_exactly_ignoring_case() {
        let list = vec![entry("0000000a-000000000000000a", true)];
        let upper = Udid::parse("0000000A-000000000000000A").unwrap();
        assert!(pick(list.clone(), Some(&upper)).is_ok());
        let suffix = Udid::parse("000000000000000a").unwrap();
        assert_eq!(
            pick(list, Some(&suffix)).unwrap_err(),
            DeviceError::NoDevice
        );
    }

    #[test]
    fn the_same_phone_listed_twice_counts_once() {
        let list = vec![entry(A, true), entry(&A.to_uppercase(), true)];
        assert!(pick(list, None).is_ok());
    }

    #[test]
    fn errors_map_to_the_right_variants() {
        let eof = IdeviceError::Socket(std::io::Error::from(ErrorKind::UnexpectedEof));
        assert_eq!(map_error(&eof), DeviceError::Gone);
        assert_eq!(
            map_error(&IdeviceError::InvalidHostID),
            DeviceError::PairingLost
        );
        assert_eq!(map_error(&IdeviceError::DeviceNotFound), DeviceError::Gone);
        assert!(matches!(
            map_error(&IdeviceError::Socket(std::io::Error::from(
                ErrorKind::TimedOut
            ))),
            DeviceError::Transport(_)
        ));
    }

    /// A usbmuxd that accepts and then says nothing.
    async fn silent_mux() -> (MuxAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                held.push(socket);
            }
        });
        (MuxAddr::Tcp(addr), server)
    }

    #[tokio::test]
    async fn discovery_gives_up_on_a_silent_usbmuxd() {
        let (mux, server) = silent_mux().await;
        let short = Duration::from_millis(200);
        assert_eq!(
            list(&mux, short).await.unwrap_err(),
            DeviceError::Timeout(Op::Discover)
        );
        assert_eq!(
            open_at(mux, None, short).await.unwrap_err(),
            DeviceError::Timeout(Op::Discover)
        );
        server.abort();
    }

    #[test]
    fn debug_shows_no_full_udid() {
        let full = "00008110-001A2B3C4D5E6F70";
        let c = UsbConnector {
            mux: MuxAddr::Tcp("127.0.0.1:1".parse().unwrap()),
            device_id: 3,
            udid: Udid::parse(full).unwrap(),
        };
        let info = DeviceInfo {
            udid: c.udid.clone(),
            transport: Transport::Usb,
        };
        let session = Session::new(c, info);
        let shown = format!("{session:?}");
        assert!(!shown.contains(full), "{shown}");
        assert!(!shown.contains("001A2B3C4D5E"), "{shown}");
    }
}
