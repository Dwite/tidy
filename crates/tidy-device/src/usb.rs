//! USB through usbmuxd and `idevice`.
//!
//! Wire access is `Idevice::send_raw` and `Idevice::read_raw` on the `idevice` field of the service
//! client, framed by `frame.rs`. The typed `idevice` calls are not used: `get_icon_state` truncates dates
//! and drops the error text, and `get_apps` has no `ShowPlaceholders`.

use std::borrow::Cow;
use std::io::ErrorKind;

use idevice::{
    Idevice, IdeviceError, IdeviceService,
    lockdown::LockdownClient,
    provider::IdeviceProvider,
    springboardservices::SpringBoardServicesClient,
    usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdDevice},
};
use tidy_core::{DeviceError, DeviceInfo, Transport, Udid};

use crate::scrub::scrub;
use crate::session::Session;
use crate::wire::{Connector, Service, Wire};

const LABEL: &str = "tidy";

/// The service name of Installation Proxy. `idevice`'s own client sits behind the `installation_proxy`
/// feature, which also brings the package-management code. `IdeviceService` is public, so this small type
/// does the same connect (lockdown session, start service, TLS if asked) without that feature.
struct InstallationProxy {
    idevice: Idevice,
}

impl IdeviceService for InstallationProxy {
    fn service_name() -> Cow<'static, str> {
        Cow::Borrowed("com.apple.mobile.installation_proxy")
    }

    async fn from_stream(idevice: Idevice) -> Result<Self, IdeviceError> {
        Ok(Self { idevice })
    }
}

/// A phone over USB, in the shape the rest of tidy uses (O§8).
pub type IdeviceDevice = Session<UsbConnector>;

/// Opens connections to one phone through usbmuxd.
#[derive(Debug)]
pub struct UsbConnector {
    provider: idevice::provider::UsbmuxdProvider,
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

impl Connector for UsbConnector {
    type Wire = UsbWire;

    async fn connect(&self, service: Service) -> Result<UsbWire, DeviceError> {
        let idevice = match service {
            Service::SpringBoard => {
                SpringBoardServicesClient::connect(&self.provider)
                    .await
                    .map_err(|e| map_error(&e))?
                    .idevice
            }
            Service::InstallationProxy => {
                InstallationProxy::connect(&self.provider)
                    .await
                    .map_err(|e| map_error(&e))?
                    .idevice
            }
        };
        Ok(UsbWire { idevice })
    }

    async fn udid(&self) -> Result<Udid, DeviceError> {
        let mut lockdown = LockdownClient::connect(&self.provider)
            .await
            .map_err(|e| map_error(&e))?;
        let pairing = self
            .provider
            .get_pairing_file()
            .await
            .map_err(|e| map_error(&e))?;
        lockdown
            .start_session(&pairing)
            .await
            .map_err(|e| map_error(&e))?;
        let value = lockdown
            .get_value(Some("UniqueDeviceID"), None)
            .await
            .map_err(|e| map_error(&e))?;
        value
            .as_string()
            .and_then(|s| Udid::parse(s).ok())
            .ok_or_else(|| DeviceError::Protocol("lockdown gave no usable UniqueDeviceID".into()))
    }
}

impl Session<UsbConnector> {
    /// Every phone usbmuxd lists over USB.
    pub async fn discover() -> Result<Vec<DeviceInfo>, DeviceError> {
        let (_, entries) = list_entries().await?;
        Ok(usb_entries(entries)
            .into_iter()
            .filter_map(|d| info_of(&d))
            .collect())
    }

    /// Opens the one phone on USB, or the one with `udid`. With several phones and no `udid` it refuses.
    pub async fn open(udid: Option<&Udid>) -> Result<Self, DeviceError> {
        let (addr, entries) = list_entries().await?;
        let entry = pick(entries, udid)?;
        let info = info_of(&entry).ok_or(DeviceError::NoDevice)?;
        let provider = entry.to_provider(addr, LABEL);
        Ok(Session::new(UsbConnector { provider }, info))
    }
}

async fn list_entries() -> Result<(UsbmuxdAddr, Vec<UsbmuxdDevice>), DeviceError> {
    let addr = UsbmuxdAddr::from_env_var().map_err(|_| {
        DeviceError::Protocol("USBMUXD_SOCKET_ADDRESS is not a valid address".into())
    })?;
    let mut mux = addr.connect(0).await.map_err(|e| map_error(&e))?;
    let entries = mux.get_devices().await.map_err(|e| map_error(&e))?;
    Ok((addr, entries))
}

fn info_of(d: &UsbmuxdDevice) -> Option<DeviceInfo> {
    Some(DeviceInfo {
        udid: Udid::parse(&d.udid).ok()?,
        transport: Transport::Usb,
    })
}

/// USB entries with a well-formed UDID, one per phone.
fn usb_entries(entries: Vec<UsbmuxdDevice>) -> Vec<UsbmuxdDevice> {
    let mut seen: Vec<String> = Vec::new();
    entries
        .into_iter()
        .filter(|d| d.connection_type == Connection::Usb && Udid::parse(&d.udid).is_ok())
        .filter(|d| {
            let key = d.udid.to_ascii_lowercase();
            let fresh = !seen.contains(&key);
            seen.push(key);
            fresh
        })
        .collect()
}

/// The entry to open: one USB phone, matching `want` when given.
fn pick(entries: Vec<UsbmuxdDevice>, want: Option<&Udid>) -> Result<UsbmuxdDevice, DeviceError> {
    let mut usb = usb_entries(entries);
    if let Some(want) = want {
        usb.retain(|d| d.udid.eq_ignore_ascii_case(want.as_str()));
    }
    match <[UsbmuxdDevice; 1]>::try_from(usb) {
        Ok([one]) => Ok(one),
        Err(none) if none.is_empty() => Err(DeviceError::NoDevice),
        Err(many) => Err(DeviceError::Ambiguous(many.len())),
    }
}

/// Maps an `idevice` error. Pairing and disconnect cases get their own variants. The rest keep a scrubbed
/// text.
fn map_error(e: &IdeviceError) -> DeviceError {
    match e {
        IdeviceError::Socket(io)
            if matches!(
                io.kind(),
                ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
            ) =>
        {
            DeviceError::Gone
        }
        IdeviceError::DeviceNotFound | IdeviceError::NoEstablishedConnection => DeviceError::Gone,
        IdeviceError::InvalidHostID => DeviceError::PairingLost,
        _ => DeviceError::Transport(scrub(&format!("{e}")).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(udid: &str, connection_type: Connection) -> UsbmuxdDevice {
        UsbmuxdDevice {
            connection_type,
            udid: udid.into(),
            device_id: 1,
        }
    }

    fn net() -> Connection {
        Connection::Network(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
    }

    const A: &str = "00000001-0000000000000001";
    const B: &str = "00000002-0000000000000002";

    #[test]
    fn network_entries_are_ignored() {
        let got = pick(vec![entry(A, net()), entry(B, Connection::Usb)], None).unwrap();
        assert_eq!(got.udid, B);
        assert_eq!(
            pick(vec![entry(A, net())], None).unwrap_err(),
            DeviceError::NoDevice
        );
    }

    #[test]
    fn two_usb_phones_without_a_udid_are_refused() {
        let both = vec![entry(A, Connection::Usb), entry(B, Connection::Usb)];
        assert_eq!(
            pick(both.clone(), None).unwrap_err(),
            DeviceError::Ambiguous(2)
        );
        let want = Udid::parse(B).unwrap();
        assert_eq!(pick(both, Some(&want)).unwrap().udid, B);
    }

    #[test]
    fn a_requested_udid_must_match_exactly_ignoring_case() {
        let list = vec![entry("0000000a-000000000000000a", Connection::Usb)];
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
        let list = vec![
            entry(A, Connection::Usb),
            entry(&A.to_uppercase(), Connection::Usb),
        ];
        assert!(pick(list, None).is_ok());
    }

    #[test]
    fn malformed_udids_are_dropped() {
        assert_eq!(
            pick(vec![entry("../x", Connection::Usb)], None).unwrap_err(),
            DeviceError::NoDevice
        );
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
}
