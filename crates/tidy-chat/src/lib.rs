//! tidy chat: sign in with ChatGPT, stream answers from the Responses API, and run the model's
//! tool calls over [`ModelTools`](tidy_engine::ModelTools) (O§1, O§9).
//!
//! This is a model surface. It depends on `tidy-engine` without the feature `human-gate`, so it
//! holds `ModelTools` and nothing that can approve or send: `request_apply` files a request and
//! returns `pending`, and the user approves in the app. `tests/gate.rs` and CI fail when the
//! feature shows up in this crate's dependency tree.
//!
//! - [`Auth`]: the credential (a ChatGPT sign-in or an API key) kept in a [`TokenStore`], its
//!   refresh, and the browser flow ([`Auth::begin_sign_in`], [`SignIn`]).
//! - [`Chat`]: a conversation. [`Chat::send`] starts a [`Turn`], a stream of [`ChatEvent`]s for
//!   the panel: text deltas, tool calls, [`ChatEvent::ApprovalRequested`] with the request id for
//!   the approval sheet, an error or the end.
//!
//! Nothing here logs. No `Debug` or `Display` text shows a token, a key, a code, a response body
//! or a layout (G17); `tests/canary.rs` checks it.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions
)]

mod auth;
mod chat;
mod config;
mod creds;
mod event;
mod http;
mod jwt;
mod pkce;
mod retry;
mod schema;
mod secret;
mod signin;
mod sse;
mod store;
mod stream;
mod wire;

pub use auth::{Auth, AuthConfig, AuthError, Bearer, CODEX_CLIENT_ID};
pub use chat::{Chat, Turn};
pub use config::{ChatConfig, DEFAULT_INSTRUCTIONS, Limits};
pub use creds::{ChatGptTokens, Credential, SignedIn};
pub use event::{ChatError, ChatEvent, ToolResult, TurnSummary};
pub use pkce::{BadVerifier, Pkce};
pub use schema::{ToolDef, drop_nulls, strictify, tool_def};
pub use secret::Secret;
pub use signin::SignIn;
#[cfg(target_os = "macos")]
pub use store::KeychainStore;
pub use store::{MemTokenStore, StoreError, TokenStore};
pub use tokio_util::sync::CancellationToken;
