//! tidy device: read-only access to an iPhone over USB (O§8, PR 8).
//!
//! - [`Device`](tidy_core::Device) is the port, in `tidy-core`. [`Session`] implements it over a
//!   [`Connector`], which opens [`Wire`]s. [`IdeviceDevice`] is the USB one, through usbmuxd and `idevice`
//!   `=0.1.68`.
//! - Every message is a 4-byte big-endian length and a plist. The reader checks the length against a cap
//!   before it allocates (G2).
//! - Replies stay raw. A SpringBoard error reply is `DeviceError::DeviceSaid` (G4). An empty, partial or
//!   failed inventory is an error (G7).
//! - `BackupStore` keeps each raw state reply in a private file. Unix only: the store is not built for
//!   other targets, so nothing writes phone data there without private file modes.
//!
//! Nothing here changes the phone. The wire commands are the closed enum [`Command`], all reads. The
//! `read_only_guard` test fails when a write command or a write-capable `idevice` feature appears. The write
//! path is a later PR and needs the user's approval.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions,
    // Trait impls of `async fn` that have nothing to await (in-memory wires, `from_stream`).
    clippy::unused_async_trait_impl
)]

#[cfg(unix)]
pub mod backup;
pub mod command;
mod frame;
mod inventory;
mod lockdown;
mod mux;
mod pairing;
#[cfg(unix)]
pub mod private;
mod scrub;
pub mod session;
pub mod usb;
pub mod wire;

#[cfg(unix)]
pub use backup::{BackupError, BackupPath, BackupStore, read_and_backup};
pub use command::Command;
pub use session::{Limits, Session};
pub use usb::{DISCOVER_TIMEOUT, IdeviceDevice, UsbConnector, UsbWire};
pub use wire::{Connector, Service, Wire};
