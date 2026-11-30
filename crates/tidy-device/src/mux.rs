//! A usbmuxd client with capped reads. A closed set of requests, none of which changes the phone or the
//! pair records.
//!
//! usbmuxd frames each message with a 16-byte little-endian header: total length (header included),
//! version (1, XML plist), message type (8, plist) and a tag, then the plist. The reader checks the length
//! against [`MAX_REPLY`] before it allocates (G2), and the version, message type and echoed tag before it
//! reads the body. The body goes through core's bounded parse with [`LIMITS`], so deep nesting cannot
//! overflow the stack. `idevice`'s own usbmuxd client allocates whatever the length field says, so tidy
//! does not use it.

#[cfg(unix)]
use std::path::PathBuf;

use bytes::Bytes;
use plist::{Dictionary, Value};
use tidy_core::{DecodeLimits, DeviceError, RawMessage, Udid};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::scrub::detail;

/// Largest usbmuxd reply body. A device list or a pair record is a few KiB.
pub(crate) const MAX_REPLY: u32 = 1024 * 1024;

/// Bounds on the plist of one usbmuxd reply. A `ListDevices` reply is 4 levels deep and about 30 nodes
/// per phone. A pair record reply is one dictionary of a few keys.
const LIMITS: DecodeLimits = DecodeLimits {
    max_bytes: MAX_REPLY as usize,
    max_depth: 8,
    max_nodes: 16 * 1024,
};

const HEADER: u32 = 16;
const VERSION_XML: u32 = 1;
const MESSAGE_PLIST: u32 = 8;

/// Where usbmuxd listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MuxAddr {
    #[cfg(unix)]
    Unix(PathBuf),
    Tcp(std::net::SocketAddr),
}

impl MuxAddr {
    /// `USBMUXD_SOCKET_ADDRESS` when set (`host:port` or a socket path), else the platform default.
    pub(crate) fn from_env() -> Result<Self, DeviceError> {
        let bad = || DeviceError::Protocol("USBMUXD_SOCKET_ADDRESS is not a valid address");
        match std::env::var_os("USBMUXD_SOCKET_ADDRESS") {
            Some(v) => {
                let v = v.into_string().map_err(|_| bad())?;
                if v.contains(':') {
                    return v.parse().map(Self::Tcp).map_err(|_| bad());
                }
                #[cfg(unix)]
                return Ok(Self::Unix(PathBuf::from(v)));
                #[cfg(not(unix))]
                return Err(bad());
            }
            None => {
                #[cfg(unix)]
                return Ok(Self::Unix(PathBuf::from("/var/run/usbmuxd")));
                #[cfg(not(unix))]
                return Ok(Self::Tcp(std::net::SocketAddr::from((
                    [127, 0, 0, 1],
                    27015,
                ))));
            }
        }
    }

    pub(crate) async fn open(&self) -> Result<Box<dyn idevice::ReadWrite>, DeviceError> {
        let io = |e: std::io::Error| crate::usb::map_io(&e);
        Ok(match self {
            #[cfg(unix)]
            Self::Unix(path) => Box::new(tokio::net::UnixStream::connect(path).await.map_err(io)?),
            Self::Tcp(addr) => Box::new(tokio::net::TcpStream::connect(addr).await.map_err(io)?),
        })
    }
}

/// One usbmuxd request.
#[derive(Debug)]
pub(crate) enum MuxRequest<'a> {
    ListDevices,
    /// The pair record of one phone. It holds the host key for the lockdown TLS session.
    ReadPairRecord(&'a Udid),
    /// Turns this usbmuxd connection into a tunnel to `port` on the phone.
    Connect {
        device_id: u32,
        port: u16,
    },
}

impl MuxRequest<'_> {
    fn dictionary(&self) -> Dictionary {
        let mut d = Dictionary::new();
        match self {
            Self::ListDevices => {
                d.insert("MessageType".into(), "ListDevices".into());
            }
            Self::ReadPairRecord(udid) => {
                d.insert("MessageType".into(), "ReadPairRecord".into());
                d.insert("PairRecordID".into(), udid.as_str().into());
            }
            Self::Connect { device_id, port } => {
                d.insert("MessageType".into(), "Connect".into());
                d.insert("DeviceID".into(), (*device_id).into());
                // usbmuxd reads the port in network byte order.
                d.insert("PortNumber".into(), port.to_be().into());
            }
        }
        d.insert("ClientVersionString".into(), "tidy".into());
        d.insert("ProgName".into(), "tidy".into());
        d.insert("kLibUSBMuxVersion".into(), 3.into());
        d
    }

    fn packet(&self, tag: u32) -> Vec<u8> {
        let mut body = Vec::new();
        Value::Dictionary(self.dictionary())
            .to_writer_xml(&mut body)
            .expect("an XML plist write to a Vec cannot fail");
        let len = u32::try_from(body.len()).expect("a request is small") + HEADER;
        let mut out = Vec::with_capacity(len as usize);
        for word in [len, VERSION_XML, MESSAGE_PLIST, tag] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.extend_from_slice(&body);
        out
    }
}

/// Sends one request and reads one reply, capped at `max` bytes of body.
pub(crate) async fn exchange<S: AsyncRead + AsyncWrite + Unpin + ?Sized>(
    socket: &mut S,
    request: &MuxRequest<'_>,
    tag: u32,
    max: u32,
) -> Result<Dictionary, DeviceError> {
    let io = |e: std::io::Error| crate::usb::map_io(&e);
    socket.write_all(&request.packet(tag)).await.map_err(io)?;
    let mut head = [0u8; HEADER as usize];
    socket.read_exact(&mut head).await.map_err(io)?;
    let word = |i: usize| u32::from_le_bytes(head[i * 4..i * 4 + 4].try_into().expect("4 bytes"));
    let Some(len) = word(0).checked_sub(HEADER).filter(|&l| l > 0) else {
        return Err(DeviceError::Protocol("usbmuxd reply header is short"));
    };
    if len > max {
        return Err(DeviceError::TooLarge(len));
    }
    if word(1) != VERSION_XML || word(2) != MESSAGE_PLIST {
        return Err(DeviceError::Protocol(
            "usbmuxd reply is not an XML plist message",
        ));
    }
    if word(3) != tag {
        return Err(DeviceError::Protocol(
            "usbmuxd reply tag is not the request's",
        ));
    }
    let mut body = vec![0u8; len as usize];
    socket.read_exact(&mut body).await.map_err(io)?;
    let reply = RawMessage::parse_with(Bytes::from(body), &LIMITS)
        .map_err(|_| DeviceError::Protocol("usbmuxd reply is not a usable plist"))?;
    match reply.value() {
        Value::Dictionary(d) => Ok(d.clone()),
        _ => Err(DeviceError::Protocol(
            "usbmuxd reply is not a plist dictionary",
        )),
    }
}

/// One phone in a `ListDevices` reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MuxDevice {
    pub device_id: u32,
    pub udid: Udid,
    pub usb: bool,
}

/// The phones of a `ListDevices` reply. Entries without a usable id or UDID are skipped.
pub(crate) fn devices(reply: &Dictionary) -> Result<Vec<MuxDevice>, DeviceError> {
    let Some(Value::Array(list)) = reply.get("DeviceList") else {
        return Err(DeviceError::Protocol("usbmuxd device list is missing"));
    };
    Ok(list
        .iter()
        .filter_map(|entry| {
            let entry = entry.as_dictionary()?;
            let props = entry.get("Properties")?.as_dictionary()?;
            Some(MuxDevice {
                device_id: u32::try_from(entry.get("DeviceID")?.as_unsigned_integer()?).ok()?,
                udid: Udid::parse(props.get("SerialNumber")?.as_string()?).ok()?,
                usb: props.get("ConnectionType")?.as_string()? == "USB",
            })
        })
        .collect())
}

/// The bytes of a `ReadPairRecord` reply.
pub(crate) fn pair_record(reply: &Dictionary) -> Result<&[u8], DeviceError> {
    match reply.get("PairRecordData") {
        Some(Value::Data(d)) => Ok(d),
        _ => Err(DeviceError::PairingLost),
    }
}

/// Checks a `Connect` result: a `Result` message whose `Number` is 0. 3 means the phone refused the port.
pub(crate) fn connected(reply: &Dictionary) -> Result<(), DeviceError> {
    if reply.get("MessageType").and_then(Value::as_string) != Some("Result") {
        return Err(DeviceError::Protocol(
            "usbmuxd connect reply is not a Result",
        ));
    }
    match reply.get("Number").and_then(Value::as_unsigned_integer) {
        Some(0) => Ok(()),
        Some(2) => Err(DeviceError::Gone),
        Some(n) => Err(DeviceError::DeviceSaid(detail(&format!(
            "usbmuxd result {n}"
        )))),
        None => Err(DeviceError::Protocol("usbmuxd connect reply has no result")),
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::duplex;

    use super::*;

    /// The tag `serve` sends its request with.
    const TAG: u32 = 7;

    fn header(total: u32, version: u32, message: u32, tag: u32) -> Vec<u8> {
        let mut out = Vec::new();
        for word in [total, version, message, tag] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out
    }

    fn reply_with_header(total: u32) -> Vec<u8> {
        header(total, VERSION_XML, MESSAGE_PLIST, TAG)
    }

    fn framed_reply(body: &[u8]) -> Vec<u8> {
        let mut bytes = reply_with_header(u32::try_from(body.len()).unwrap() + HEADER);
        bytes.extend_from_slice(body);
        bytes
    }

    fn result_xml(number: u64) -> Vec<u8> {
        let mut d = Dictionary::new();
        d.insert("MessageType".into(), "Result".into());
        d.insert("Number".into(), number.into());
        let mut body = Vec::new();
        Value::Dictionary(d).to_writer_xml(&mut body).unwrap();
        body
    }

    async fn serve(bytes: Vec<u8>, max: u32) -> Result<Dictionary, DeviceError> {
        let (mut client, mut server) = duplex(64 * 1024);
        tokio::spawn(async move {
            let mut sink = [0u8; 4096];
            let _ = server.read(&mut sink).await;
            server.write_all(&bytes).await.unwrap();
            // Keep the pipe open, so a reader that wants more bytes waits instead of seeing EOF.
            std::future::pending::<()>().await;
        });
        exchange(&mut client, &MuxRequest::ListDevices, TAG, max).await
    }

    #[tokio::test]
    async fn a_huge_length_is_refused_before_allocation() {
        let got = serve(reply_with_header(u32::MAX), MAX_REPLY).await;
        assert_eq!(got, Err(DeviceError::TooLarge(u32::MAX - HEADER)));
    }

    #[tokio::test]
    async fn a_length_shorter_than_the_header_is_a_protocol_error() {
        for total in [0, 15, 16] {
            assert!(matches!(
                serve(reply_with_header(total), MAX_REPLY).await,
                Err(DeviceError::Protocol(_))
            ));
        }
    }

    #[tokio::test]
    async fn a_good_reply_round_trips() {
        let body = result_xml(0);
        let got = serve(framed_reply(&body), MAX_REPLY).await.unwrap();
        let want: Value = plist::from_bytes(&body).unwrap();
        assert_eq!(&got, want.as_dictionary().unwrap());
        assert!(connected(&got).is_ok());
    }

    #[tokio::test]
    async fn a_reply_with_a_wrong_header_is_refused() {
        let body = result_xml(0);
        let total = u32::try_from(body.len()).unwrap() + HEADER;
        for head in [
            header(total, 0, MESSAGE_PLIST, TAG),
            header(total, VERSION_XML, 1, TAG),
            header(total, VERSION_XML, MESSAGE_PLIST, TAG + 1),
        ] {
            let mut bytes = head;
            bytes.extend_from_slice(&body);
            assert!(matches!(
                serve(bytes, MAX_REPLY).await,
                Err(DeviceError::Protocol(_))
            ));
        }
    }

    #[tokio::test]
    async fn deep_nesting_under_the_size_cap_is_a_protocol_error() {
        // About 750 KiB, under `MAX_REPLY`. A recursive parse of 50 000 levels overflows the stack.
        let n = 50_000;
        let body = format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\">{}{}</plist>",
            "<array>".repeat(n),
            "</array>".repeat(n)
        );
        assert!(body.len() < MAX_REPLY as usize);
        assert!(matches!(
            serve(framed_reply(body.as_bytes()), MAX_REPLY).await,
            Err(DeviceError::Protocol(_))
        ));
    }

    #[test]
    fn connect_needs_a_result_message() {
        let mut d = Dictionary::new();
        d.insert("Number".into(), 0.into());
        assert!(matches!(connected(&d), Err(DeviceError::Protocol(_))));
        d.insert("MessageType".into(), "Attached".into());
        assert!(matches!(connected(&d), Err(DeviceError::Protocol(_))));
        d.insert("MessageType".into(), "Result".into());
        assert_eq!(connected(&d), Ok(()));
        d.insert("Number".into(), 2.into());
        assert_eq!(connected(&d), Err(DeviceError::Gone));
    }

    #[test]
    fn request_header_is_little_endian_and_counts_itself() {
        let p = MuxRequest::Connect {
            device_id: 5,
            port: 62078,
        }
        .packet(9);
        let len = u32::from_le_bytes(p[..4].try_into().unwrap());
        assert_eq!(len as usize, p.len());
        assert_eq!(&p[4..16], &[1, 0, 0, 0, 8, 0, 0, 0, 9, 0, 0, 0]);
        let d: Value = plist::from_bytes(&p[16..]).unwrap();
        let d = d.as_dictionary().unwrap();
        assert_eq!(d["MessageType"].as_string(), Some("Connect"));
        assert_eq!(
            d["PortNumber"].as_unsigned_integer(),
            Some(u64::from(62078u16.to_be()))
        );
    }

    #[test]
    fn device_list_skips_broken_entries() {
        let xml = r#"<?xml version="1.0"?><plist version="1.0"><dict><key>DeviceList</key><array>
            <dict><key>DeviceID</key><integer>3</integer><key>Properties</key><dict>
              <key>ConnectionType</key><string>USB</string>
              <key>SerialNumber</key><string>00008110-001A2B3C4D5E6F70</string></dict></dict>
            <dict><key>DeviceID</key><integer>4</integer><key>Properties</key><dict>
              <key>ConnectionType</key><string>Network</string>
              <key>SerialNumber</key><string>00000001-0000000000000001</string></dict></dict>
            <dict><key>DeviceID</key><integer>5</integer><key>Properties</key><dict>
              <key>ConnectionType</key><string>USB</string>
              <key>SerialNumber</key><string>../x</string></dict></dict>
            <string>junk</string>
            </array></dict></plist>"#;
        let d: Value = plist::from_bytes(xml.as_bytes()).unwrap();
        let got = devices(d.as_dictionary().unwrap()).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].device_id, 3);
        assert!(got[0].usb);
        assert!(!got[1].usb);
    }
}
