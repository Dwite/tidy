//! tidy: arrange an iPhone Home Screen from a Mac.
//!
//! The editor ([`state::Tidy`]) holds a core `Session` and does every pure edit in the UI thread.
//! Device calls run on the engine thread ([`engine`]). [`view`] draws the window; [`geo`] and
//! [`aim`] hold the arithmetic of a drag, so a drag costs no layout. [`demo`] is the synthetic
//! phone the app opens on.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions,
    // Trait impls of `async fn` that have nothing to await (the in-memory Demo phone).
    clippy::unused_async_trait_impl
)]

pub mod aim;
pub mod art;
pub mod changes;
pub mod chat;
pub mod demo;
pub mod engine;
pub mod geo;
pub mod labels;
pub mod marks;
pub mod scenes;
pub mod sheet;
pub mod state;
pub mod view;
