//! A secret string. Its `Debug` shows nothing of the value (G17): tokens, keys, the PKCE verifier
//! and the authorization code all travel in this type.

use serde::{Deserialize, Serialize};

/// A secret. `Debug` prints `Secret(<redacted>)`; there is no `Display`. [`Secret::expose`] gives
/// the text to the one place that sends it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret, to put in a request or a store. Never for a message.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}
