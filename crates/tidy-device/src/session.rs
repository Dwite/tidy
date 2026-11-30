//! `Session`: the [`Device`] implementation over any [`Connector`].
//!
//! Each call opens a new connection, sends one request, reads one reply and drops the connection. Nothing
//! is reused (P22). Every call has a timeout. Every reply is checked for a SpringBoard error envelope
//! before anything else sees it (G4).

use std::time::Duration;

use bytes::Bytes;
use plist::Value;
use tidy_core::{
    BundleId, Device, DeviceError, DeviceInfo, Op, RawInventory, RawMetrics, RawReply, Udid,
    error_envelope,
};

use crate::command::Command;
use crate::frame::{read_frame, write_frame};
use crate::inventory;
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
#[derive(Debug)]
pub struct Session<C> {
    connector: C,
    info: DeviceInfo,
    limits: Limits,
}

impl<C: Connector> Session<C> {
    pub fn new(connector: C, info: DeviceInfo) -> Self {
        Self {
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

    /// One request and one reply on a fresh connection.
    async fn exchange(
        &self,
        command: &Command,
        op: Op,
        max: u32,
        timeout: Duration,
    ) -> Result<Vec<u8>, DeviceError> {
        let run = async {
            let mut wire = self.connector.connect(command.service()).await?;
            write_frame(&mut wire, &command.xml()).await?;
            read_frame(&mut wire, max).await
        };
        tokio::time::timeout(timeout, run)
            .await
            .map_err(|_| DeviceError::Timeout(op))?
    }

    /// Parse a reply within core's limits and turn an error envelope into `DeviceSaid` (G4).
    fn parse(bytes: Vec<u8>) -> Result<RawReply, DeviceError> {
        let reply = RawReply::parse(Bytes::from(bytes))
            .map_err(|e| DeviceError::Protocol(scrub(&e.to_string()).into()))?;
        if let Some(msg) = error_envelope(&reply) {
            return Err(DeviceError::DeviceSaid(scrub(&msg).into()));
        }
        Ok(reply)
    }

    /// The `pngData` of an image reply. `None` when the reply is a dictionary without it.
    fn png(reply: &RawReply) -> Result<Option<Bytes>, DeviceError> {
        let Value::Dictionary(d) = reply.value() else {
            return Err(DeviceError::Protocol(
                "image reply is not a dictionary".into(),
            ));
        };
        match d.get("pngData") {
            None => Ok(None),
            Some(Value::Data(data)) if data.is_empty() => Ok(None),
            Some(Value::Data(data)) if data.starts_with(PNG_SIGNATURE) => {
                Ok(Some(Bytes::copy_from_slice(data)))
            }
            Some(Value::Data(_)) => Err(DeviceError::Protocol("pngData is not a PNG".into())),
            Some(_) => Err(DeviceError::Protocol("pngData is not data".into())),
        }
    }
}

impl<C: Connector> Device for Session<C> {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    async fn identify(&self) -> Result<Udid, DeviceError> {
        tokio::time::timeout(self.limits.timeout, self.connector.udid())
            .await
            .map_err(|_| DeviceError::Timeout(Op::Identify))?
    }

    async fn read_icon_state(&self) -> Result<RawReply, DeviceError> {
        let l = &self.limits;
        let bytes = self
            .exchange(
                &Command::GetIconState,
                Op::IconState,
                l.max_reply,
                l.timeout,
            )
            .await?;
        Self::parse(bytes)
    }

    async fn read_inventory(&self) -> Result<RawInventory, DeviceError> {
        let l = &self.limits;
        let bytes = self
            .exchange(&Command::LookupApps, Op::Inventory, l.max_reply, l.timeout)
            .await?;
        inventory::check(Self::parse(bytes)?)
    }

    async fn read_metrics(&self) -> Result<RawMetrics, DeviceError> {
        let l = &self.limits;
        let bytes = self
            .exchange(&Command::GetMetrics, Op::Metrics, l.max_reply, l.timeout)
            .await?;
        let reply = Self::parse(bytes)?;
        if !matches!(reply.value(), Value::Dictionary(_)) {
            return Err(DeviceError::Protocol(
                "metrics reply is not a dictionary".into(),
            ));
        }
        Ok(RawMetrics::new(reply))
    }

    async fn icon_png(&self, id: &BundleId) -> Result<Option<Bytes>, DeviceError> {
        let l = &self.limits;
        let bytes = self
            .exchange(
                &Command::GetIconPng(id.clone()),
                Op::IconPng,
                l.max_image,
                l.timeout,
            )
            .await?;
        Self::png(&Self::parse(bytes)?)
    }

    async fn wallpaper_png(&self) -> Result<Option<Bytes>, DeviceError> {
        let l = &self.limits;
        let bytes = self
            .exchange(
                &Command::GetWallpaper,
                Op::Wallpaper,
                l.max_image,
                l.wallpaper_timeout,
            )
            .await?;
        Self::png(&Self::parse(bytes)?)
    }
}
