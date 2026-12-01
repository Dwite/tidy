//! The lockdown requests tidy sends. A closed set, all reads or session setup.
//!
//! Lockdown frames like every service: a 4-byte big-endian length, then a plist. `usb.rs` sends these
//! through the capped framing in `frame.rs`. `idevice`'s own lockdown client reads whatever the length
//! field says, so tidy does not use it.

use plist::{Dictionary, Value};
use tidy_core::{DecodeLimits, DeviceError, RawMessage, Udid};

use crate::scrub::detail;

/// The lockdown port on the phone.
pub(crate) const PORT: u16 = 62078;

/// Largest lockdown reply. Real ones are under 4 KiB `[inf]`.
pub(crate) const MAX_REPLY: u32 = 1024 * 1024;

/// Bounds on the plist of one lockdown reply. The replies tidy asks for are one flat dictionary.
const LIMITS: DecodeLimits = DecodeLimits {
    max_bytes: MAX_REPLY as usize,
    max_depth: 8,
    max_nodes: 4 * 1024,
};

const LABEL: &str = "tidy";

/// One lockdown request. No `Debug`: `StartSession` holds the host id and the system BUID of the
/// pair record.
pub(crate) enum LockdownRequest<'a> {
    /// Starts a TLS session with the host identity from the pair record.
    StartSession {
        host_id: &'a str,
        system_buid: &'a str,
    },
    /// Reads `UniqueDeviceID`.
    GetUdid,
    /// Starts one service and returns its port.
    StartService(&'a str),
}

impl LockdownRequest<'_> {
    pub(crate) fn xml(&self) -> Vec<u8> {
        let mut d = Dictionary::new();
        d.insert("Label".into(), LABEL.into());
        match self {
            Self::StartSession {
                host_id,
                system_buid,
            } => {
                d.insert("Request".into(), "StartSession".into());
                d.insert("HostID".into(), (*host_id).into());
                d.insert("SystemBUID".into(), (*system_buid).into());
            }
            Self::GetUdid => {
                d.insert("Request".into(), "GetValue".into());
                d.insert("Key".into(), "UniqueDeviceID".into());
            }
            Self::StartService(name) => {
                d.insert("Request".into(), "StartService".into());
                d.insert("Service".into(), (*name).into());
            }
        }
        let mut out = Vec::new();
        Value::Dictionary(d)
            .to_writer_xml(&mut out)
            .expect("an XML plist write to a Vec cannot fail");
        out
    }
}

/// The reply as a dictionary, with a lockdown `Error` turned into an error.
pub(crate) fn reply(bytes: Vec<u8>) -> Result<Dictionary, DeviceError> {
    let reply = RawMessage::parse_with(bytes.into(), &LIMITS)
        .map_err(|_| DeviceError::Protocol("lockdown reply is not a usable plist"))?;
    let Value::Dictionary(d) = reply.value() else {
        return Err(DeviceError::Protocol("lockdown reply is not a dictionary"));
    };
    match d.get("Error") {
        None => Ok(d.clone()),
        Some(Value::String(e)) if matches!(e.as_str(), "InvalidHostID" | "SessionInactive") => {
            Err(DeviceError::PairingLost)
        }
        Some(Value::String(e)) => Err(DeviceError::DeviceSaid(detail(e))),
        Some(_) => Err(DeviceError::DeviceSaid(detail("lockdown error"))),
    }
}

/// A `StartSession` reply must ask for TLS.
pub(crate) fn session_started(d: &Dictionary) -> Result<(), DeviceError> {
    match d.get("EnableSessionSSL") {
        Some(Value::Boolean(true)) => Ok(()),
        _ => Err(DeviceError::Protocol("lockdown session without TLS")),
    }
}

pub(crate) fn udid(d: &Dictionary) -> Result<Udid, DeviceError> {
    d.get("Value")
        .and_then(Value::as_string)
        .and_then(|s| Udid::parse(s).ok())
        .ok_or(DeviceError::Protocol(
            "lockdown gave no usable UniqueDeviceID",
        ))
}

/// The port of a started service, and whether it wants TLS.
pub(crate) fn service(d: &Dictionary) -> Result<(u16, bool), DeviceError> {
    let port = d
        .get("Port")
        .and_then(Value::as_unsigned_integer)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p != 0)
        .ok_or(DeviceError::Protocol("lockdown gave no service port"))?;
    let tls = matches!(d.get("EnableServiceSSL"), Some(Value::Boolean(true)));
    Ok((port, tls))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xml(body: &str) -> Vec<u8> {
        format!("<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>{body}</dict></plist>")
            .into_bytes()
    }

    #[test]
    fn requests_have_the_expected_shape() {
        let d: Value = plist::from_bytes(&LockdownRequest::GetUdid.xml()).unwrap();
        let d = d.as_dictionary().unwrap();
        assert_eq!(d["Request"].as_string(), Some("GetValue"));
        assert_eq!(d["Key"].as_string(), Some("UniqueDeviceID"));
        let d: Value =
            plist::from_bytes(&LockdownRequest::StartService("com.apple.x").xml()).unwrap();
        assert_eq!(
            d.as_dictionary().unwrap()["Service"].as_string(),
            Some("com.apple.x")
        );
    }

    #[test]
    fn errors_map_and_keep_text_out_of_display() {
        assert_eq!(
            reply(xml("<key>Error</key><string>InvalidHostID</string>")),
            Err(DeviceError::PairingLost)
        );
        let e = reply(xml(
            "<key>Error</key><string>Alice's iPhone is locked</string>",
        ))
        .unwrap_err();
        assert!(matches!(e, DeviceError::DeviceSaid(_)));
        assert!(!e.to_string().contains("Alice"));
        assert!(!format!("{e:?}").contains("Alice"));
    }

    #[test]
    fn deep_or_repeated_replies_are_refused() {
        let deep = format!(
            "<key>Value</key>{}{}",
            "<array>".repeat(20),
            "</array>".repeat(20)
        );
        assert!(matches!(reply(xml(&deep)), Err(DeviceError::Protocol(_))));
        let twice = "<key>Port</key><integer>1</integer><key>Port</key><integer>2</integer>";
        assert!(matches!(reply(xml(twice)), Err(DeviceError::Protocol(_))));
    }

    #[test]
    fn service_needs_a_port() {
        let d = reply(xml(
            "<key>Port</key><integer>49152</integer><key>EnableServiceSSL</key><true/>",
        ))
        .unwrap();
        assert_eq!(service(&d), Ok((49152, true)));
        let d = reply(xml("<key>Port</key><integer>70000</integer>")).unwrap();
        assert!(service(&d).is_err());
        let d = reply(xml("<key>EnableSessionSSL</key><false/>")).unwrap();
        assert!(session_started(&d).is_err());
    }
}
