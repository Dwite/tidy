//! `Session`: the [`Device`] implementation over any [`Connector`].
//!
//! Each call opens a new connection, sends one request, reads one reply and drops the connection. Nothing
//! is reused (P22). Every call has a timeout. Every reply is checked for a SpringBoard error envelope
//! before anything else sees it (G4).
//!
//! Every request is a look at the phone, recorded in [`Looks`] in one place, `Session::exchange`:
//! before the request goes out, so an error envelope, a transport error or a timeout voids every earlier
//! proof, and again with the reply once a one-message reply is whole.

use std::fmt;
use std::time::Duration;

use bytes::Bytes;
use plist::Value;
use tidy_core::{
    BundleId, Device, DeviceError, DeviceInfo, Looks, Op, PngBytes, RawError, RawInventory,
    RawMessage, RawMetrics, RawReply, Udid, error_envelope_in,
};

use crate::command::Command;
use crate::frame::{read_frame, write_frame};
use crate::inventory::Lookup;
use crate::scrub::scrub;
use crate::wire::Connector;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Caps and timeouts. The frame caps are checked before any allocation (G2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest state, inventory or metrics reply, in bytes. Real replies are well under 1 MiB `[inf]`.
    pub max_reply: u32,
    /// Largest icon or wallpaper reply, in bytes.
    pub max_image: u32,
    /// Time for one call: connect, request and reply.
    pub timeout: Duration,
    /// Time for the wallpaper call (G18). The phone may drop the request, and then nothing answers.
    pub wallpaper_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_reply: 16 * 1024 * 1024,
            max_image: 32 * 1024 * 1024,
            timeout: Duration::from_secs(20),
            wallpaper_timeout: Duration::from_secs(3),
        }
    }
}

/// A phone reached through `C`.
pub struct Session<C> {
    connector: C,
    info: DeviceInfo,
    limits: Limits,
    looks: Looks,
}

impl<C> fmt::Debug for Session<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `DeviceInfo` prints only the length of the UDID. The connector is left out: it may hold transport detail.
        f.debug_struct("Session")
            .field("info", &self.info)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

/// How one reply message is parsed. SpringBoard replies are binary plists ([`RawReply`]): XML is
/// refused. An Installation Proxy reply is a [`RawMessage`]: its form was never measured on a phone.
pub(crate) trait Parsed: Sized {
    fn parse(bytes: Bytes) -> Result<Self, RawError>;
    fn value(&self) -> &Value;
}

impl Parsed for RawReply {
    fn parse(bytes: Bytes) -> Result<Self, RawError> {
        RawReply::parse(bytes)
    }

    fn value(&self) -> &Value {
        RawReply::value(self)
    }
}

impl Parsed for RawMessage {
    fn parse(bytes: Bytes) -> Result<Self, RawError> {
        RawMessage::parse(bytes)
    }

    fn value(&self) -> &Value {
        RawMessage::value(self)
    }
}

/// How the reply messages of one request are read and when they end.
pub(crate) trait Replies {
    /// How each message is parsed.
    type Msg: Parsed;
    type Out;

    /// Takes one checked reply. `Some` ends the exchange; `None` asks for the next message.
    fn push(&mut self, reply: Self::Msg) -> Result<Option<Self::Out>, DeviceError>;

    /// The reply a session may judge, if `out` is one: the last look in [`Looks`].
    fn judged(_out: &Self::Out) -> Option<&RawReply> {
        None
    }

    /// The most messages one request may get.
    fn max_messages(&self) -> usize;
}

/// One request, one reply.
struct Single;

impl Replies for Single {
    type Msg = RawReply;
    type Out = RawReply;

    fn push(&mut self, reply: RawReply) -> Result<Option<RawReply>, DeviceError> {
        Ok(Some(reply))
    }

    fn judged(out: &RawReply) -> Option<&RawReply> {
        Some(out)
    }

    fn max_messages(&self) -> usize {
        1
    }
}

impl<C: Connector> Session<C> {
    pub fn new(connector: C, info: DeviceInfo) -> Self {
        Self {
            looks: Looks::of_phone(&info.udid),
            connector,
            info,
            limits: Limits::default(),
        }
    }

    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// One request on a fresh connection, and its reply messages until `replies` says the reply is whole.
    ///
    /// The one place that records looks: the request may reach the phone, so earlier proofs die before it
    /// goes out, whatever comes back (an error envelope, a transport error, a timeout). A whole one-message
    /// reply is then the last look.
    async fn exchange<R: Replies + Send>(
        &self,
        command: &Command,
        op: Op,
        max: u32,
        timeout: Duration,
        mut replies: R,
    ) -> Result<R::Out, DeviceError> {
        let run = async {
            let mut wire = self.connector.connect(command.service()).await?;
            write_frame(&mut wire, &command.xml()).await?;
            for _ in 0..replies.max_messages() {
                if let Some(out) =
                    replies.push(Self::parse::<R::Msg>(read_frame(&mut wire, max).await?)?)?
                {
                    return Ok(out);
                }
            }
            Err(DeviceError::Protocol("too many reply messages"))
        };
        self.looks.saw_other();
        let out = tokio::time::timeout(timeout, run)
            .await
            .map_err(|_| DeviceError::Timeout(op))??;
        if let Some(reply) = R::judged(&out) {
            self.looks.saw(reply);
        }
        Ok(out)
    }

    /// Parse a reply within core's limits and turn an error envelope into `DeviceSaid` (G4).
    fn parse<M: Parsed>(bytes: Vec<u8>) -> Result<M, DeviceError> {
        let reply = M::parse(Bytes::from(bytes)).map_err(|e| match e {
            RawError::NotBinary => DeviceError::Protocol("reply is not a binary plist"),
            _ => DeviceError::Protocol("reply is not a usable plist"),
        })?;
        if let Some(msg) = error_envelope_in(reply.value()) {
            return Err(DeviceError::DeviceSaid(msg.map(scrub)));
        }
        Ok(reply)
    }

    /// The `pngData` of an image reply. `None` when the reply is a dictionary without it.
    fn png(reply: &RawReply) -> Result<Option<PngBytes>, DeviceError> {
        let Value::Dictionary(d) = reply.value() else {
            return Err(DeviceError::Protocol("image reply is not a dictionary"));
        };
        match d.get("pngData") {
            None => Ok(None),
            Some(Value::Data(data)) if data.is_empty() => Ok(None),
            Some(Value::Data(data)) if data.starts_with(PNG_SIGNATURE) => {
                Ok(Some(PngBytes::new(Bytes::copy_from_slice(data))))
            }
            Some(Value::Data(_)) => Err(DeviceError::Protocol("pngData is not a PNG")),
            Some(_) => Err(DeviceError::Protocol("pngData is not data")),
        }
    }
}

impl<C: Connector> Device for Session<C> {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn looks(&self) -> &Looks {
        &self.looks
    }

    async fn identify(&self) -> Result<Udid, DeviceError> {
        tokio::time::timeout(self.limits.timeout, self.connector.udid())
            .await
            .map_err(|_| DeviceError::Timeout(Op::Identify))?
    }

    async fn read_icon_state(&self) -> Result<RawReply, DeviceError> {
        let l = &self.limits;
        self.exchange(
            &Command::GetIconState,
            Op::IconState,
            l.max_reply,
            l.timeout,
            Single,
        )
        .await
    }

    async fn read_inventory(&self) -> Result<RawInventory, DeviceError> {
        let l = &self.limits;
        self.exchange(
            &Command::LookupApps,
            Op::Inventory,
            l.max_reply,
            l.timeout,
            Lookup::default(),
        )
        .await
    }

    async fn read_metrics(&self) -> Result<RawMetrics, DeviceError> {
        let l = &self.limits;
        let reply = self
            .exchange(
                &Command::GetMetrics,
                Op::Metrics,
                l.max_reply,
                l.timeout,
                Single,
            )
            .await?;
        if !matches!(reply.value(), Value::Dictionary(_)) {
            return Err(DeviceError::Protocol("metrics reply is not a dictionary"));
        }
        Ok(RawMetrics::new(reply))
    }

    async fn icon_png(&self, id: &BundleId) -> Result<Option<PngBytes>, DeviceError> {
        let l = &self.limits;
        let reply = self
            .exchange(
                &Command::GetIconPng(id.clone()),
                Op::IconPng,
                l.max_image,
                l.timeout,
                Single,
            )
            .await?;
        Self::png(&reply)
    }

    async fn wallpaper_png(&self) -> Result<Option<PngBytes>, DeviceError> {
        let l = &self.limits;
        let reply = self
            .exchange(
                &Command::GetWallpaper,
                Op::Wallpaper,
                l.max_image,
                l.wallpaper_timeout,
                Single,
            )
            .await?;
        Self::png(&reply)
    }
}
