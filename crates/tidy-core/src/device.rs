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
use crate::layout::Grid;
use crate::looks::Looks;
use crate::metrics::MetricsError;
use crate::raw::{RawMessage, RawReply};

crate::text::private_text! {
    /// A device UDID. It identifies one phone, so it is private text: `Debug` and `Display` show
    /// only its length. [`Udid::as_str`] gives the value to program logic (a directory name, a
    /// lockdown request, a key).
    ///
    /// Only ASCII hex digits and `-` are accepted, 8 to 64 characters. That also makes the value
    /// safe as a directory name.
    Udid
}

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

    /// Case-insensitive equality. usbmuxd and lockdown may disagree on case.
    pub fn same_device(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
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

/// The bytes of one PNG from the phone: an app icon or the wallpaper.
///
/// The image is the phone's own data (G17), so `Debug` shows only its length, such as
/// `PngBytes(<1024 bytes>)`, and there is no `Display`. [`PngBytes::bytes`] gives the bytes, to
/// draw them.
#[derive(Clone, PartialEq, Eq)]
pub struct PngBytes(Bytes);

impl PngBytes {
    pub fn new(bytes: impl Into<Bytes>) -> Self {
        Self(bytes.into())
    }

    /// The image, to decode and draw. Never for a message.
    pub fn bytes(&self) -> &Bytes {
        &self.0
    }

    pub fn into_bytes(self) -> Bytes {
        self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for PngBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PngBytes(<{} bytes>)", self.0.len())
    }
}

/// The reply to the Installation Proxy `Lookup`, proven complete (G7).
///
/// The only constructor, [`RawInventory::new`], takes the message that holds `LookupResult` and
/// the message whose `Status` is `Complete`. They are one message when the phone sends both
/// together. A reply that never said `Complete` (a progress message such as
/// `BrowsingApplications`) cannot become a `RawInventory`, so it cannot feed a write.
///
/// A [`RawMessage`], not a [`RawReply`]: the form Installation Proxy replies in was never measured on a
/// phone, so XML is read too (strict: no CDATA, no loose dates). It is never a layout.
#[derive(Clone, Debug, PartialEq)]
pub struct RawInventory(RawMessage);

fn root_dict(reply: &RawMessage) -> Result<&plist::Dictionary, InventoryFault> {
    reply.value().as_dictionary().ok_or(InventoryFault::Partial(
        "a lookup message is not a dictionary",
    ))
}

impl RawInventory {
    /// `result` is the message with `LookupResult`. `complete` is the message with `Status`
    /// `Complete`: the same message, or a later one with no `LookupResult` of its own. A status in
    /// `result` other than `Complete` is fine only when a separate `complete` follows it.
    pub fn new(result: RawMessage, complete: &RawMessage) -> Result<Self, InventoryFault> {
        let root = root_dict(&result)?;
        if !root.contains_key("LookupResult") {
            return Err(InventoryFault::Partial("no LookupResult"));
        }
        let done = root_dict(complete)?;
        if done.get("Status").and_then(plist::Value::as_string) != Some("Complete") {
            return Err(InventoryFault::Incomplete);
        }
        let same = result.bytes() == complete.bytes();
        if !same && done.contains_key("LookupResult") {
            return Err(InventoryFault::Partial("two lookup results"));
        }
        Ok(Self(result))
    }

    /// The message that holds `LookupResult`.
    pub fn reply(&self) -> &RawMessage {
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
    Discover,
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
            Self::Discover => "discover",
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

/// Text that a phone or a transport sent. It can name the phone, the owner or an app, so neither
/// `Display` nor `Debug` shows it. [`Detail::reveal`] gives the text, for a diagnostic the user asks for.
#[derive(Clone, PartialEq, Eq)]
pub struct Detail(Arc<str>);

impl Detail {
    pub fn new(text: impl Into<Arc<str>>) -> Self {
        Self(text.into())
    }

    /// The text. Do not log it by default.
    pub fn reveal(&self) -> &str {
        &self.0
    }

    /// A new detail made from this one's text by `f`, for a transformation such as a scrub. The
    /// text goes from detail to detail and never through a call to [`Detail::reveal`], so every
    /// `reveal` stays a place that shows the text to a person.
    #[must_use]
    pub fn map(&self, f: impl FnOnce(&str) -> String) -> Self {
        Self::new(f(&self.0))
    }
}

impl fmt::Debug for Detail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Detail(<hidden>)")
    }
}

/// Why an inventory cannot be used (G7). Every one of these blocks a write.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InventoryFault {
    #[error("no installed User or System apps in the reply")]
    Empty,
    /// The reason is fixed text from tidy, never text from the phone.
    #[error("reply is partial: {0}")]
    Partial(&'static str),
    /// No message of the reply had `Status` `Complete`.
    #[error("the reply did not end with Complete")]
    Incomplete,
}

/// What a device call can fail with.
///
/// `Display` and `Debug` print fixed text only: no UDID, no device name and no bundle id. Text from the
/// phone or the transport sits in a [`Detail`], which neither prints.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DeviceError {
    #[error("transport failed")]
    Transport(Detail),
    #[error("timeout during {0}")]
    Timeout(Op),
    /// The reason is fixed text from tidy, never text from the phone.
    #[error("protocol: {0}")]
    Protocol(&'static str),
    /// A SpringBoard, Installation Proxy or lockdown error reply (G4). Not a decode failure.
    #[error("the phone answered with an error")]
    DeviceSaid(Detail),
    /// The frame length field is over the cap. Nothing was allocated.
    #[error("reply frame of {0} bytes is over the limit")]
    TooLarge(u32),
    /// The inventory is unusable (G7).
    #[error("inventory unusable: {0}")]
    Inventory(InventoryFault),
    /// The metrics reply is not one tidy knows. A write takes no default grid in its place.
    #[error("metrics unusable: {0}")]
    Metrics(MetricsError),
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
///
/// Every call that sends a request records the phone's answer in [`Device::looks`], whatever it is: a
/// reply, an error envelope, or a transport error or timeout once the request may have gone out. A
/// [`Session`](crate::Session) made with these looks takes a proof only for the last answer.
pub trait Device: Send + Sync {
    /// From discovery.
    fn info(&self) -> &DeviceInfo;

    /// The record of this phone's answers. Hand it to [`Session::read`](crate::Session::read).
    fn looks(&self) -> &Looks;

    /// The UDID the phone reports now, from lockdown. The caller compares it with [`Device::info`].
    fn identify(&self) -> impl Future<Output = Result<Udid, DeviceError>> + Send;

    /// `getIconState` with `formatVersion` `"2"`, on a new connection.
    fn read_icon_state(&self) -> impl Future<Output = Result<RawReply, DeviceError>> + Send;

    /// Installation Proxy `Lookup` with `ShowPlaceholders`. An empty, partial or failed reply is an
    /// error (G7).
    fn read_inventory(&self) -> impl Future<Output = Result<RawInventory, DeviceError>> + Send;

    fn read_metrics(&self) -> impl Future<Output = Result<RawMetrics, DeviceError>> + Send;

    /// The phone's grid now: a fresh [`Device::read_metrics`], parsed by [`Grid::from_metrics`].
    /// A failed read is the read's own error (a device may refuse a reply that is not a
    /// dictionary as [`DeviceError::Protocol`]); a reply the parser does not know is
    /// [`DeviceError::Metrics`]. Either way there is no fallback to [`Grid::default`]. A write to
    /// a phone takes its grid from here.
    fn read_grid(&self) -> impl Future<Output = Result<Grid, DeviceError>> + Send {
        async move {
            let m = self.read_metrics().await?;
            Grid::from_metrics(&m).map_err(DeviceError::Metrics)
        }
    }

    /// The PNG of one app icon. `None` when the phone has none (web clips, widgets).
    fn icon_png(
        &self,
        id: &BundleId,
    ) -> impl Future<Output = Result<Option<PngBytes>, DeviceError>> + Send;

    /// The Home Screen wallpaper PNG, with a short timeout (G18). Any error means: draw a neutral
    /// backdrop. Never substitute a preview image.
    fn wallpaper_png(&self) -> impl Future<Output = Result<Option<PngBytes>, DeviceError>> + Send;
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
    fn udid_prints_only_its_length() {
        for s in [
            "01234567",
            "00008110-001A2B3C4D5E6F70",
            "0123456789abcdef0123456789abcdef01234567",
        ] {
            let u = Udid::parse(s).unwrap();
            let n = s.len();
            assert_eq!(u.to_string(), format!("Udid(<{n} bytes>)"));
            assert_eq!(format!("{u:?}"), format!("Udid(<{n} bytes>)"));
            assert_eq!(format!("{u:#?}"), format!("Udid(<{n} bytes>)"));
            assert_eq!(u.as_str(), s);
        }
        let info = DeviceInfo {
            udid: Udid::parse("00008110-001A2B3C4D5E6F70").unwrap(),
            transport: Transport::Usb,
        };
        assert!(!format!("{info:?}").contains("6F70"), "{info:?}");
    }

    #[test]
    fn errors_never_print_phone_text() {
        let secret = "com.example.secret on Alice's iPhone 00008110-001A2B3C4D5E6F70";
        let errors = [
            DeviceError::Transport(Detail::new(secret)),
            DeviceError::DeviceSaid(Detail::new(secret)),
            DeviceError::Protocol("x"),
            DeviceError::Inventory(InventoryFault::Partial("x")),
            DeviceError::Metrics(MetricsError::Missing("homeScreenIconRows")),
            DeviceError::Metrics(MetricsError::UnknownKeys(2)),
        ];
        for e in errors {
            for shown in [e.to_string(), format!("{e:?}")] {
                for leak in ["com.example.secret", "Alice", "001A2B3C4D5E6F70"] {
                    assert!(!shown.contains(leak), "{shown}");
                }
            }
        }
        assert_eq!(Detail::new(secret).reveal(), secret);
        let mapped = Detail::new(secret).map(|s| s.replace("Alice", "<name>"));
        assert!(
            mapped
                .reveal()
                .starts_with("com.example.secret on <name>'s")
        );
    }

    #[test]
    fn a_png_prints_only_its_length() {
        let png = PngBytes::new(&b"\x89PNG\r\n\x1a\nsecret"[..]);
        for shown in [format!("{png:?}"), format!("{png:#?}")] {
            assert_eq!(shown, "PngBytes(<14 bytes>)");
        }
        assert_eq!(&png.bytes()[8..], b"secret");
    }

    #[test]
    fn same_device_ignores_case() {
        let a = Udid::parse("00008110-001a2b3c4d5e6f70").unwrap();
        let b = Udid::parse("00008110-001A2B3C4D5E6F70").unwrap();
        assert!(a.same_device(&b));
        assert_ne!(a, b);
    }
}
