//! The two claims tidy reads from a ChatGPT token, without checking its signature.
//!
//! Codex CLI does the same (`codex-rs/login/src/token_data.rs`): the token comes straight from
//! the token endpoint over TLS, and the claims only pick a header value (`chatgpt-account-id`)
//! and a refresh time. Nothing here decides who may do what.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;

#[derive(Deserialize)]
struct Claims {
    #[serde(default)]
    exp: Option<u64>,
    #[serde(rename = "https://api.openai.com/auth", default)]
    auth: Option<AuthClaims>,
}

#[derive(Deserialize)]
struct AuthClaims {
    #[serde(default)]
    chatgpt_account_id: Option<String>,
}

fn claims(jwt: &str) -> Option<Claims> {
    let payload = jwt.split('.').nth(1)?;
    // Some encoders pad; the URL-safe no-pad decoder refuses `=`.
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// `exp` (seconds since the Unix epoch), when the token is a JWT that has one.
pub fn expiry(jwt: &str) -> Option<u64> {
    claims(jwt)?.exp
}

/// The ChatGPT account the token is for: the claim `chatgpt_account_id` under
/// `https://api.openai.com/auth`.
pub fn account_id(jwt: &str) -> Option<String> {
    claims(jwt)?
        .auth?
        .chatgpt_account_id
        .filter(|s| !s.is_empty())
}

/// A JWT with the given payload and no usable signature. For tests.
#[cfg(test)]
pub fn test_jwt(payload: &serde_json::Value) -> String {
    let h = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let p = URL_SAFE_NO_PAD.encode(payload.to_string());
    format!("{h}.{p}.sig")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_exp_and_account_id() {
        let t = test_jwt(&json!({
            "exp": 1_900_000_000u64,
            "https://api.openai.com/auth": {"chatgpt_account_id": "acct-1"}
        }));
        assert_eq!(expiry(&t), Some(1_900_000_000));
        assert_eq!(account_id(&t).as_deref(), Some("acct-1"));
    }

    #[test]
    fn missing_or_broken_claims_are_none() {
        assert_eq!(expiry("not a jwt"), None);
        assert_eq!(account_id("a.!!!.c"), None);
        let t = test_jwt(&json!({"sub": "x"}));
        assert_eq!((expiry(&t), account_id(&t)), (None, None));
        let empty = test_jwt(&json!({"https://api.openai.com/auth": {"chatgpt_account_id": ""}}));
        assert_eq!(account_id(&empty), None);
    }
}
