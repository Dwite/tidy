//! The HTTP client: reqwest over rustls (`ring`), no OpenSSL.

use std::sync::Once;
use std::time::Duration;

/// Install the `ring` crypto provider as the process default, once. reqwest is built without a
/// provider (see `Cargo.toml`) and refuses to build a client until one is installed. When the
/// host app already installed a provider, that one stays.
pub fn install_crypto_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// One client for the token endpoint and the model: no total timeout (a stream lives as long as
/// the answer), a connect timeout, and no redirects (neither endpoint redirects, and a redirect
/// would carry the bearer elsewhere).
pub fn client(connect_timeout: Duration) -> Result<reqwest::Client, reqwest::Error> {
    install_crypto_provider();
    reqwest::Client::builder()
        .user_agent(concat!("tidy-chat/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(connect_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

/// Read at most `cap` bytes of a response body, as text. For an error body: its error code is
/// read and nothing else of it is kept.
pub async fn read_capped(resp: reqwest::Response, cap: usize) -> String {
    use futures_util::StreamExt;
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        let room = cap.saturating_sub(buf.len());
        buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if buf.len() >= cap {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// The OAuth or API error code in an error body: `{"error": "code"}`, `{"error": {"code": ..}}`
/// or `{"error": {"type": ..}}`. Lowercased, and `None` unless it is a short word.
pub fn error_code(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let e = v.get("error")?;
    let code = e
        .as_str()
        .or_else(|| e.get("code").and_then(serde_json::Value::as_str))
        .or_else(|| e.get("type").and_then(serde_json::Value::as_str))?;
    let ok = !code.is_empty()
        && code.len() <= 64
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    ok.then(|| code.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::error_code;

    #[test]
    fn error_codes_in_the_three_shapes() {
        assert_eq!(
            error_code(r#"{"error":"Invalid_Grant"}"#).as_deref(),
            Some("invalid_grant")
        );
        assert_eq!(
            error_code(r#"{"error":{"code":"refresh_token_expired","message":"x"}}"#).as_deref(),
            Some("refresh_token_expired")
        );
        assert_eq!(
            error_code(r#"{"error":{"type":"usage_limit_reached"}}"#).as_deref(),
            Some("usage_limit_reached")
        );
    }

    #[test]
    fn odd_codes_are_none() {
        assert_eq!(error_code("not json"), None);
        assert_eq!(error_code(r#"{"error":"has spaces and text"}"#), None);
        assert_eq!(
            error_code(&format!(r#"{{"error":"{}"}}"#, "a".repeat(65))),
            None
        );
        assert_eq!(error_code(r#"{"detail":"x"}"#), None);
    }
}
