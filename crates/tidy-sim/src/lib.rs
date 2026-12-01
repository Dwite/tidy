//! tidy sim: a fake SpringBoard (O§8). A model of the phone, not a stub.
//!
//! The sim keeps its own state (`SbState`), parses every write with the `plist` crate itself and applies
//! SpringBoard's documented behaviour, including the hazards that make a wrong write corrupt the Home
//! Screen. It imports nothing from `tidy-core`, so a codec bug in core cannot hide itself here.
//!
//! - `SimDevice` is the wire level: `get_icon_state`, `set_icon_state`, `lookup`, `metrics`. Sync.
//! - `SimSession` adds connections, a virtual step counter and a `WireEvent` log. Fault scripts
//!   (`Faults`) need the `faults` feature, which only tests turn on (G15).
//! - `Quirks` picks the iOS profile. `fixture` builds synthetic phones. `arb` holds proptest strategies.
//!
//! The async `Device` trait arrives with the engine PR. Synthetic data only (P40).

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions,
    clippy::doc_markdown
)]

pub mod apply;
pub mod arb;
mod dates;
pub mod device;
pub mod fixture;
pub mod model;
pub mod place;
pub mod quirks;
pub mod session;

pub use apply::{Reject, SetNote, SetOutcome, SetResult};
pub use device::{LookupOptions, SimDevice};
pub use model::{
    App, AppKind, FAKE_UDID, Footprint, Grid, GridError, Icon, IconKey, IconKind, Page, SbState,
    Slot, Where, Widget,
};
pub use quirks::{Quirks, ReplyMode, WebReturn};
#[cfg(feature = "faults")]
pub use session::Faults;
pub use session::{
    ConnId, FaultKind, FaultScript, NoFaults, SessionError, SimSession, WireEvent, WireStep,
};
