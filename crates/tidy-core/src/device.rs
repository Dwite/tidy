//! The device port (O§8). A trait and its plain types; core performs no I/O.
//!
//! The trait returns raw bytes for state, inventory and metrics. Parsing and decode happen in core, so a
//! fake SpringBoard exercises the real decoder.
//!
//! This is the read-only half (PR 8). The send half arrives in the write PR, with the user's approval.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use bytes::Bytes;

use crate::id::BundleId;
use crate::raw::RawReply;

/// A device UDID. Display and Debug show only the first and last 4 characters, so a log line or a panic
/// message never carries the full value. [`Udid::as_str`] gives the full value.
///
/// Only ASCII hex digits and `-` are accepted, 8 to 64 characters. That also makes the value safe as a
/// directory name.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Udid(Arc<str>);

/// The text is not a UDID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a UDID: expected 8 to 64 ASCII hex digits or dashes")]
pub struct BadUdid;

impl Udid {
    pub fn parse(s: &str) -> Result<Self, BadUdid> {
        let ok =
            (8..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
        if ok {
            Ok(Self(Arc::from(s)))
        } else {
            Err(BadUdid)
        }
    }

    /// The full value. Handle with care: it identifies one phone.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// First and last 4 characters, for logs.
    pub fn redacted(&self) -> String {
        format!("{}…{}", &self.0[..4], &self.0[self.0.len() - 4..])
    }

    /// Case-insensitive equality. usbmuxd and lockdown may disagree on case.
    pub fn same_device(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl fmt::Display for Udid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted())
    }
}

impl fmt::Debug for Udid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Udid({})", self.redacted())
    }
}

/// How a phone is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Transport {
    Usb,
}

/// What discovery found. No device name: it is personal data and nothing needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub udid: Udid,
    pub transport: Transport,
}

/// The reply to the Installation Proxy `Lookup`. The device crate has checked that it is not an error,
/// not empty and not partial (G7). Core decodes it.
#[derive(Clone, Debug, PartialEq)]
pub struct RawInventory(RawReply);

impl RawInventory {
    pub fn new(reply: RawReply) -> Self {
        Self(reply)
    }

    pub fn reply(&self) -> &RawReply {
        &self.0
    }

    pub fn bytes(&self) -> &Bytes {
        self.0.bytes()
    }
}

/// The reply to `getHomeScreenIconMetrics`.
#[derive(Clone, Debug, PartialEq)]
pub struct RawMetrics(RawReply);

impl RawMetrics {
    pub fn new(reply: RawReply) -> Self {
        Self(reply)
    }

    pub fn reply(&self) -> &RawReply {
        &self.0
    }

    pub fn bytes(&self) -> &Bytes {
        self.0.bytes()
    }
}

/// The step that failed or timed out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Op {
    Connect,
    Identify,
    IconState,
    Inventory,
    Metrics,
    IconPng,
    Wallpaper,
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect => "connect",
            Self::Identify => "identify",
            Self::IconState => "read icon state",
            Self::Inventory => "read inventory",
            Self::Metrics => "read metrics",
            Self::IconPng => "read icon",
            Self::Wallpaper => "read wallpaper",
        })
    }
}

/// Why an inventory cannot be used (G7). Every one of these blocks a write.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InventoryFault {
    #[error("no installed User or System apps in the reply")]
    Empty,
    #[error("reply is partial: {0}")]
    Partial(Arc<str>),
}

/// What a device call can fail with. Texts are scrubbed: no UDID and no bundle id.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DeviceError {
    #[error("transport: {0}")]
    Transport(Arc<str>),
    #[error("timeout during {0}")]
    Timeout(Op),
    #[error("protocol: {0}")]
    Protocol(Arc<str>),
    /// A SpringBoard or Installation Proxy error reply (G4). Not a decode failure.
    #[error("device said: {0}")]
    DeviceSaid(Arc<str>),
    /// The frame length field is over the cap. Nothing was allocated.
    #[error("reply frame of {0} bytes is over the limit")]
    TooLarge(u32),
    /// The inventory is unusable (G7).
    #[error("inventory unusable: {0}")]
    Inventory(InventoryFault),
    #[error("pairing lost: unlock the phone and tap Trust")]
    PairingLost,
    #[error("the phone went away")]
    Gone,
    #[error("no matching phone on USB")]
    NoDevice,
    #[error("{0} phones match; pick one by UDID")]
    Ambiguous(usize),
}

/// A phone, read-only. Each call opens its own service connection and closes it before it returns.
///
/// Every reply is raw. A reply that is a SpringBoard error envelope is `DeviceError::DeviceSaid`, never
/// a value for decode (G4).
pub trait Device: Send + Sync {
    /// From discovery.
    fn info(&self) -> &DeviceInfo;

    /// The UDID the phone reports now, from lockdown. The caller compares it with [`Device::info`].
    fn identify(&self) -> impl Future<Output = Result<Udid, DeviceError>> + Send;

    /// `getIconState` with `formatVersion` `"2"`, on a new connection.
    fn read_icon_state(&self) -> impl Future<Output = Result<RawReply, DeviceError>> + Send;

    /// Installation Proxy `Lookup` with `ShowPlaceholders`. An empty, partial or failed reply is an
    /// error (G7).
    fn read_inventory(&self) -> impl Future<Output = Result<RawInventory, DeviceError>> + Send;

    fn read_metrics(&self) -> impl Future<Output = Result<RawMetrics, DeviceError>> + Send;

    /// The PNG of one app icon. `None` when the phone has none (web clips, widgets).
    fn icon_png(
        &self,
        id: &BundleId,
    ) -> impl Future<Output = Result<Option<Bytes>, DeviceError>> + Send;

    /// The Home Screen wallpaper PNG, with a short timeout (G18). Any error means: draw a neutral
    /// backdrop. Never substitute a preview image.
    fn wallpaper_png(&self) -> impl Future<Output = Result<Option<Bytes>, DeviceError>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn udid_accepts_both_real_forms_and_the_fake_one() {
        for ok in [
            "00000000-0000000000000000",
            "00008110-001A2B3C4D5E6F70",
            "0123456789abcdef0123456789abcdef01234567",
        ] {
            assert!(Udid::parse(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn udid_rejects_paths_and_odd_text() {
        for bad in [
            "",
            "short",
            "../../etc/passwd",
            "0000 0000-0000",
            "0000000g-0000",
            "é0000000-0000",
        ] {
            assert_eq!(Udid::parse(bad), Err(BadUdid), "{bad}");
        }
        assert!(Udid::parse(&"a".repeat(65)).is_err());
    }

    #[test]
    fn udid_never_prints_in_full() {
        let u = Udid::parse("00008110-001A2B3C4D5E6F70").unwrap();
        assert_eq!(u.to_string(), "0000…6F70");
        assert_eq!(format!("{u:?}"), "Udid(0000…6F70)");
        assert_eq!(u.as_str(), "00008110-001A2B3C4D5E6F70");
    }

    #[test]
    fn same_device_ignores_case() {
        let a = Udid::parse("00008110-001a2b3c4d5e6f70").unwrap();
        let b = Udid::parse("00008110-001A2B3C4D5E6F70").unwrap();
        assert!(a.same_device(&b));
        assert_ne!(a, b);
    }
}
