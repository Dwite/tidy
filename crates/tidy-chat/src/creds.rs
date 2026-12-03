//! What tidy keeps to talk to the model: ChatGPT tokens or an API key.

use serde::{Deserialize, Serialize};

use crate::secret::Secret;

/// The tokens a ChatGPT sign-in returns.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatGptTokens {
    pub access_token: Secret,
    pub refresh_token: Secret,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<Secret>,
    /// The ChatGPT account (a workspace), sent as the header `chatgpt-account-id`. From the
    /// `https://api.openai.com/auth` claim of the ID token, else of the access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// When the access token expires (seconds since the Unix epoch): its `exp` claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

impl std::fmt::Debug for ChatGptTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChatGptTokens(<redacted>)")
    }
}

/// How the user is signed in.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Credential {
    /// Sign in with ChatGPT: the plan's quota, through the ChatGPT backend.
    ChatGpt(ChatGptTokens),
    /// An OpenAI API key: the API's own billing.
    ApiKey { key: Secret },
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ChatGpt(_) => f.write_str("Credential::ChatGpt(<redacted>)"),
            Self::ApiKey { .. } => f.write_str("Credential::ApiKey(<redacted>)"),
        }
    }
}

/// Who is signed in, without any secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SignedIn {
    No,
    ChatGpt,
    ApiKey,
}

impl Credential {
    pub fn signed_in(&self) -> SignedIn {
        match self {
            Self::ChatGpt(_) => SignedIn::ChatGpt,
            Self::ApiKey { .. } => SignedIn::ApiKey,
        }
    }
}
