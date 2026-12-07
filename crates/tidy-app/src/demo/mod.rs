//! Demo mode: a synthetic phone in memory (O§8). Every name, id and URL here is made up.
//!
//! [`seed`] builds the Home Screen the app opens on. [`DemoPhone`] puts the fake SpringBoard of
//! `tidy-sim` behind the core `Device` port and the engine's `WriteDevice` port, so the app runs
//! the real apply runner against it. Real-device mode is not wired yet: the seam is
//! [`crate::engine::Backend`].

pub mod parts;
mod phone;
mod seed;

pub use phone::{DEMO_NAME, DemoPhone, SendRecord};
pub use seed::seed;
