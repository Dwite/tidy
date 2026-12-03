//! The sign-in state: which credential is stored, a bearer for a request, and the token refresh.
//!
//! Pattern and constants follow OpenAI's open-source Codex CLI ("Sign in with ChatGPT"), read
//! from `openai/codex` at `56f63e4` (`codex-rs/login`). See [`AuthConfig`] for what is verified
//! against that source and what is not. Live sign-in has not been run.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::creds::{ChatGptTokens, Credential, SignedIn};
use crate::http;
use crate::jwt;
use crate::secret::Secret;
use crate::signin::{self, SignIn};
use crate::store::{StoreError, TokenStore};

/// Codex CLI's OAuth client id (`codex-rs/login/src/auth/manager.rs`, `CLIENT_ID`). A public
/// client: it has no secret. The authorization server only accepts the redirect URIs registered
/// for it: `http://127.0.0.1:1455/auth/callback`, and `1457` as the fallback port.
pub const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

/// What the sign-in talks to and how it identifies itself.
///
/// Verified against the Codex source (`openai/codex` at `56f63e4`):
/// - issuer `https://auth.openai.com`; endpoints `/oauth/authorize` and `/oauth/token`
///   (`login/src/server.rs`);
/// - the client id above; PKCE S256; loopback redirect `http://127.0.0.1:<port>/auth/callback`
///   on port 1455, then 1457 (`server.rs`, `DEFAULT_PORT` and `FALLBACK_PORT`);
/// - the extra authorization parameters `id_token_add_organizations=true` and
///   `codex_cli_simplified_flow=true`, and an `originator` (`server.rs`, `build_authorize_url`);
/// - the code exchange is a form POST; the refresh is a JSON POST with `grant_type`,
///   `client_id` and `refresh_token` (`login/src/oauth/client.rs`).
///
/// Assumptions, not checked against the live service:
/// - the `originator` value `tidy` (Codex sends `codex_cli_rs`) and the `scope` below (Codex also
///   asks for `api.connectors.read` and `api.connectors.invoke`, which tidy does not need);
/// - the server keeps accepting Codex's client id from another application.
#[derive(Clone, Debug)]
pub struct AuthConfig {
    pub issuer: String,
    pub client_id: String,
    pub originator: String,
    pub scope: String,
    /// Ports to try for the loopback callback, in order. `0` asks the system for a free port
    /// (tests; the real server accepts only the registered ones).
    pub callback_ports: Vec<u16>,
    /// A token request waits this long for an answer.
    pub token_timeout: Duration,
    /// The user has this long to finish in the browser.
    pub sign_in_timeout: Duration,
    /// An access token this close to its expiry is refreshed before use.
    pub refresh_skew: Duration,
    pub connect_timeout: Duration,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            issuer: "https://auth.openai.com".to_owned(),
            client_id: CODEX_CLIENT_ID.to_owned(),
            originator: "tidy".to_owned(),
            scope: "openid profile email offline_access".to_owned(),
            callback_ports: vec![1455, 1457],
            token_timeout: Duration::from_secs(45),
            sign_in_timeout: Duration::from_secs(600),
            refresh_skew: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(10),
        }
    }
}

/// Why a sign-in step failed. `Display` and `Debug` show the kind only: no token, code, URL or
/// response text (G17).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AuthError {
    /// Nobody is signed in, or the refresh token no longer works. Sign in again.
    #[error("sign-in required")]
    SignInRequired,
    /// The user refused in the browser.
    #[error("the sign-in was denied in the browser")]
    Denied,
    /// The browser did not finish in time.
    #[error("the sign-in timed out")]
    TimedOut,
    #[error("the sign-in was cancelled")]
    Cancelled,
    /// No callback port was free.
    #[error("no local port is free for the sign-in callback")]
    NoPort,
    /// The token endpoint could not be reached.
    #[error("the sign-in server did not answer")]
    Network,
    /// The token endpoint answered with a status that is not a sign-out. Try again later.
    #[error("the sign-in server answered with status {0}")]
    Server(u16),
    /// The token endpoint's answer does not parse, or lacks a token.
    #[error("the sign-in server's answer is not usable")]
    BadResponse,
    #[error("the API key is empty or has characters a header cannot carry")]
    BadApiKey,
    #[error("no random bytes")]
    NoRandom,
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// A secret for one request: what to send as `Authorization` and, for ChatGPT, the account.
#[derive(Clone)]
pub struct Bearer {
    pub(crate) token: Secret,
    pub(crate) account_id: Option<String>,
    pub(crate) kind: SignedIn,
}

impl Bearer {
    pub fn kind(&self) -> SignedIn {
        self.kind
    }
}

impl std::fmt::Debug for Bearer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Bearer(<redacted>)")
    }
}

pub(crate) struct AuthInner {
    pub(crate) cfg: AuthConfig,
    pub(crate) http: reqwest::Client,
    store: Arc<dyn TokenStore>,
    /// One refresh at a time: a refresh token is single-use, so two at once would burn it.
    refresh: tokio::sync::Mutex<()>,
}

/// Sign-in and the credential store. Clones share one state.
#[derive(Clone)]
pub struct Auth(pub(crate) Arc<AuthInner>);

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Auth(<redacted>)")
    }
}

/// The token endpoint's answer. Every field may be missing.
#[derive(Deserialize)]
#[allow(clippy::struct_field_names)]
struct TokenResponse {
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn bearer_of(c: &Credential) -> Bearer {
    match c {
        Credential::ChatGpt(t) => Bearer {
            token: t.access_token.clone(),
            account_id: t.account_id.clone(),
            kind: SignedIn::ChatGpt,
        },
        Credential::ApiKey { key } => Bearer {
            token: key.clone(),
            account_id: None,
            kind: SignedIn::ApiKey,
        },
    }
}

impl Auth {
    /// Sign-in state on `store`. Builds the HTTP client.
    pub fn new(store: Arc<dyn TokenStore>, cfg: AuthConfig) -> Result<Self, AuthError> {
        let http = http::client(cfg.connect_timeout).map_err(|_| AuthError::Network)?;
        Ok(Self(Arc::new(AuthInner {
            cfg,
            http,
            store,
            refresh: tokio::sync::Mutex::new(()),
        })))
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.0.http
    }

    async fn load(&self) -> Result<Option<Credential>, AuthError> {
        let store = Arc::clone(&self.0.store);
        // The Keychain may block on a prompt: never on an executor thread.
        let loaded = tokio::task::spawn_blocking(move || store.load())
            .await
            .map_err(|_| StoreError::Refused("the store panicked"))?;
        Ok(loaded?)
    }

    pub(crate) async fn save(&self, c: Credential) -> Result<(), AuthError> {
        let store = Arc::clone(&self.0.store);
        tokio::task::spawn_blocking(move || store.save(&c))
            .await
            .map_err(|_| StoreError::Refused("the store panicked"))??;
        Ok(())
    }

    /// Who is signed in.
    pub async fn status(&self) -> Result<SignedIn, AuthError> {
        Ok(self.load().await?.map_or(SignedIn::No, |c| c.signed_in()))
    }

    /// Keep an OpenAI API key instead of a ChatGPT sign-in (the fallback). Replaces what was
    /// stored. The key is not checked against the service here.
    pub async fn set_api_key(&self, key: &str) -> Result<(), AuthError> {
        let key = key.trim();
        let ok = !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic());
        if !ok {
            return Err(AuthError::BadApiKey);
        }
        self.save(Credential::ApiKey {
            key: Secret::new(key),
        })
        .await
    }

    /// Forget the credential. Removing nothing is not an error.
    pub async fn sign_out(&self) -> Result<(), AuthError> {
        let store = Arc::clone(&self.0.store);
        tokio::task::spawn_blocking(move || store.clear())
            .await
            .map_err(|_| StoreError::Refused("the store panicked"))??;
        Ok(())
    }

    /// The bearer for the next request. A ChatGPT access token about to expire is refreshed
    /// first.
    pub async fn bearer(&self) -> Result<Bearer, AuthError> {
        let Some(c) = self.load().await? else {
            return Err(AuthError::SignInRequired);
        };
        match &c {
            Credential::ApiKey { .. } => Ok(bearer_of(&c)),
            Credential::ChatGpt(t) if !self.expiring(t) => Ok(bearer_of(&c)),
            Credential::ChatGpt(_) => self.refresh(None).await,
        }
    }

    /// The service answered 401 to `rejected`: refresh and give the new bearer. When another
    /// caller refreshed already, the stored one is the answer and no second refresh runs. An API
    /// key cannot refresh: that is [`AuthError::SignInRequired`].
    pub async fn refresh_after_unauthorized(&self, rejected: &Bearer) -> Result<Bearer, AuthError> {
        self.refresh(Some(&rejected.token)).await
    }

    fn expiring(&self, t: &ChatGptTokens) -> bool {
        t.expires_at
            .is_some_and(|e| e <= now_secs() + self.0.cfg.refresh_skew.as_secs())
    }

    async fn refresh(&self, rejected: Option<&Secret>) -> Result<Bearer, AuthError> {
        let _one_at_a_time = self.0.refresh.lock().await;
        let Some(Credential::ChatGpt(old)) = self.load().await? else {
            return Err(AuthError::SignInRequired);
        };
        let current = bearer_of(&Credential::ChatGpt(old.clone()));
        match rejected {
            // Someone refreshed since the request that failed.
            Some(r) if *r != old.access_token => return Ok(current),
            None if !self.expiring(&old) => return Ok(current),
            _ => {}
        }
        let resp = self
            .0
            .http
            .post(format!(
                "{}/oauth/token",
                self.0.cfg.issuer.trim_end_matches('/')
            ))
            .timeout(self.0.cfg.token_timeout)
            .json(&serde_json::json!({
                "client_id": self.0.cfg.client_id,
                "grant_type": "refresh_token",
                "refresh_token": old.refresh_token.expose(),
            }))
            .send()
            .await
            .map_err(|_| AuthError::Network)?;
        let status = resp.status();
        if !status.is_success() {
            let body = http::read_capped(resp, 8192).await;
            return Err(refresh_failure(
                status.as_u16(),
                http::error_code(&body).as_deref(),
            ));
        }
        let t: TokenResponse = resp.json().await.map_err(|_| AuthError::BadResponse)?;
        let new = merge_refreshed(&old, t)?;
        let bearer = bearer_of(&Credential::ChatGpt(new.clone()));
        self.save(Credential::ChatGpt(new)).await?;
        Ok(bearer)
    }

    /// Start a ChatGPT sign-in: bind the loopback callback and build the URL to open in the
    /// user's browser. See [`SignIn`].
    pub async fn begin_sign_in(&self) -> Result<SignIn, AuthError> {
        signin::begin(self).await
    }

    /// The code from the browser becomes tokens, and the tokens are stored.
    pub(crate) async fn exchange_code(
        &self,
        code: &str,
        redirect_uri: &str,
        verifier: &str,
    ) -> Result<(), AuthError> {
        let resp = self
            .0
            .http
            .post(format!(
                "{}/oauth/token",
                self.0.cfg.issuer.trim_end_matches('/')
            ))
            .timeout(self.0.cfg.token_timeout)
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", self.0.cfg.client_id.as_str()),
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("code_verifier", verifier),
            ])
            .send()
            .await
            .map_err(|_| AuthError::Network)?;
        let status = resp.status();
        if !status.is_success() {
            // 400 and 401: the code or the verifier was refused. The user signs in again.
            return Err(if matches!(status.as_u16(), 400 | 401 | 403) {
                AuthError::SignInRequired
            } else {
                AuthError::Server(status.as_u16())
            });
        }
        let t: TokenResponse = resp.json().await.map_err(|_| AuthError::BadResponse)?;
        let (Some(access), Some(refresh)) = (t.access_token, t.refresh_token) else {
            return Err(AuthError::BadResponse);
        };
        let account_id = t
            .id_token
            .as_deref()
            .and_then(jwt::account_id)
            .or_else(|| jwt::account_id(&access));
        let tokens = ChatGptTokens {
            expires_at: jwt::expiry(&access),
            access_token: Secret::new(access),
            refresh_token: Secret::new(refresh),
            id_token: t.id_token.map(Secret::new),
            account_id,
        };
        self.save(Credential::ChatGpt(tokens)).await
    }
}

/// A refresh the server refused. `invalid_grant` and the three `refresh_token_*` codes mean the
/// refresh token is spent (Codex CLI's `classify_refresh_token_failure`), and so does a 401:
/// sign in again. Any other status may pass.
fn refresh_failure(status: u16, code: Option<&str>) -> AuthError {
    let spent = matches!(
        code,
        Some(
            "invalid_grant"
                | "refresh_token_expired"
                | "refresh_token_reused"
                | "refresh_token_invalidated"
        )
    );
    if status == 401 || spent {
        AuthError::SignInRequired
    } else {
        AuthError::Server(status)
    }
}

/// The stored tokens with what a refresh returned: a field the answer omits keeps its old value.
fn merge_refreshed(old: &ChatGptTokens, t: TokenResponse) -> Result<ChatGptTokens, AuthError> {
    let access = t.access_token.ok_or(AuthError::BadResponse)?;
    let id_token = t.id_token.map(Secret::new).or_else(|| old.id_token.clone());
    let account_id = id_token
        .as_ref()
        .and_then(|i| jwt::account_id(i.expose()))
        .or_else(|| jwt::account_id(&access))
        .or_else(|| old.account_id.clone());
    Ok(ChatGptTokens {
        expires_at: jwt::expiry(&access),
        access_token: Secret::new(access),
        refresh_token: t
            .refresh_token
            .map_or_else(|| old.refresh_token.clone(), Secret::new),
        id_token,
        account_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spent_refresh_tokens_need_a_new_sign_in() {
        for code in [
            "invalid_grant",
            "refresh_token_expired",
            "refresh_token_reused",
            "refresh_token_invalidated",
        ] {
            assert_eq!(
                refresh_failure(400, Some(code)),
                AuthError::SignInRequired,
                "{code}"
            );
        }
        assert_eq!(refresh_failure(401, None), AuthError::SignInRequired);
    }

    #[test]
    fn other_refresh_failures_may_pass() {
        assert_eq!(refresh_failure(500, None), AuthError::Server(500));
        assert_eq!(refresh_failure(429, None), AuthError::Server(429));
        assert_eq!(refresh_failure(400, Some("other")), AuthError::Server(400));
    }
}
