//! tidy: arrange an iPhone Home Screen from a Mac.

pub mod home;
pub mod layout;
pub mod view;

pub use home::{AppId, Home, Lift};
pub use view::view;
