//! The seam between tidy and a phone: raw bytes in, raw bytes out.
//!
//! [`Wire`] has the shape of `idevice::Idevice::send_raw` and `read_raw`. [`Connector`] opens one. The USB
//! implementation lives in `usb.rs`; tests use in-memory wires and a wire backed by `tidy-sim`.

use std::future::Future;

use tidy_core::{DeviceError, Udid};

/// A service on the phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    SpringBoard,
    InstallationProxy,
}

/// One open service connection. Dropping it closes the connection.
pub trait Wire: Send {
    /// Writes all of `bytes`.
    fn send(&mut self, bytes: &[u8]) -> impl Future<Output = Result<(), DeviceError>> + Send;

    /// Reads exactly `len` bytes. It allocates `len` bytes first, so the caller checks `len` against a cap
    /// before it calls (G2).
    fn recv(&mut self, len: usize) -> impl Future<Output = Result<Vec<u8>, DeviceError>> + Send;
}

/// Opens connections to one phone.
pub trait Connector: Send + Sync {
    type Wire: Wire;

    /// A new connection to `service`.
    fn connect(
        &self,
        service: Service,
    ) -> impl Future<Output = Result<Self::Wire, DeviceError>> + Send;

    /// The UDID the phone reports over lockdown.
    fn udid(&self) -> impl Future<Output = Result<Udid, DeviceError>> + Send;
}
