//! "Sign in with ChatGPT": the browser flow with a loopback callback (OAuth 2.0 authorization
//! code with PKCE, RFC 6749 and RFC 7636, and the loopback redirect of RFC 8252).
//!
//! The app opens [`SignIn::auth_url`] in the user's browser and awaits [`SignIn::finish`]. The
//! callback server listens on `127.0.0.1` only and serves one path, `/auth/callback`. A request
//! whose `state` is not ours gets a 400 and the wait goes on: a web page that fires at the
//! loopback port cannot end the user's sign-in.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::auth::{Auth, AuthError};
use crate::creds::SignedIn;
use crate::pkce::{self, Pkce};

/// A sign-in that waits for the browser.
pub struct SignIn {
    auth: Auth,
    listener: TcpListener,
    redirect_uri: String,
    auth_url: String,
    pkce: Pkce,
    state: String,
}

impl std::fmt::Debug for SignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SignIn(<redacted>)")
    }
}

/// What a connection task tells the waiting sign-in.
enum Callback {
    /// A callback with our `state` and a code. The page waits for `reply` to say how the
    /// exchange went.
    Code {
        code: String,
        reply: oneshot::Sender<bool>,
    },
    /// The provider's error, with our `state`.
    Denied,
}

pub(crate) async fn begin(auth: &Auth) -> Result<SignIn, AuthError> {
    let cfg = &auth.0.cfg;
    let pkce = Pkce::generate().map_err(|_| AuthError::NoRandom)?;
    let state = pkce::random_state().map_err(|_| AuthError::NoRandom)?;
    let mut bound = None;
    for &port in &cfg.callback_ports {
        if let Ok(l) = TcpListener::bind(("127.0.0.1", port)).await {
            bound = Some(l);
            break;
        }
    }
    let listener = bound.ok_or(AuthError::NoPort)?;
    let port = listener.local_addr().map_err(|_| AuthError::NoPort)?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/auth/callback");
    let auth_url = authorize_url(auth, &redirect_uri, &pkce, &state)?;
    Ok(SignIn {
        auth: auth.clone(),
        listener,
        redirect_uri,
        auth_url,
        pkce,
        state,
    })
}

/// The URL the browser opens. Parameters as Codex CLI sends them (`login/src/server.rs`,
/// `build_authorize_url`); `scope` and `originator` come from [`AuthConfig`](crate::AuthConfig).
fn authorize_url(
    auth: &Auth,
    redirect_uri: &str,
    pkce: &Pkce,
    state: &str,
) -> Result<String, AuthError> {
    let cfg = &auth.0.cfg;
    let mut url = reqwest::Url::parse(&format!(
        "{}/oauth/authorize",
        cfg.issuer.trim_end_matches('/')
    ))
    .map_err(|_| AuthError::BadResponse)?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &cfg.client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("code_challenge", pkce.challenge())
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state)
        .append_pair("scope", &cfg.scope)
        .append_pair("id_token_add_organizations", "true")
        .append_pair("codex_cli_simplified_flow", "true")
        .append_pair("originator", &cfg.originator);
    Ok(url.into())
}

impl SignIn {
    /// Open this in the user's browser.
    pub fn auth_url(&self) -> &str {
        &self.auth_url
    }

    /// The loopback address the provider redirects to.
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Wait for the browser, trade the code for tokens and store them. Ends with
    /// [`AuthError::TimedOut`] after [`AuthConfig::sign_in_timeout`](crate::AuthConfig), and with
    /// [`AuthError::Cancelled`] when `cancel` fires.
    pub async fn finish(self, cancel: &CancellationToken) -> Result<SignedIn, AuthError> {
        let (tx, mut rx) = mpsc::channel::<Callback>(4);
        let state: Arc<str> = Arc::from(self.state.as_str());
        let deadline = tokio::time::sleep(self.auth.0.cfg.sign_in_timeout);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                () = cancel.cancelled() => break Err(AuthError::Cancelled),
                () = &mut deadline => break Err(AuthError::TimedOut),
                accepted = self.listener.accept() => {
                    // A failed accept (too many files, a reset) is not the end of the wait.
                    if let Ok((stream, _)) = accepted {
                        tokio::spawn(serve(stream, Arc::clone(&state), tx.clone()));
                    }
                }
                Some(cb) = rx.recv() => match cb {
                    Callback::Denied => break Err(AuthError::Denied),
                    Callback::Code { code, reply } => {
                        let exchanged = tokio::select! {
                            () = cancel.cancelled() => {
                                let _ = reply.send(false);
                                break Err(AuthError::Cancelled);
                            }
                            r = self.auth.exchange_code(&code, &self.redirect_uri, self.pkce.verifier()) => r,
                        };
                        let _ = reply.send(exchanged.is_ok());
                        break exchanged.map(|()| SignedIn::ChatGpt);
                    }
                },
            }
        }
    }
}

const PAGE_OK: &str = "Signed in. You can close this tab and go back to tidy.";
const PAGE_FAILED: &str = "Sign-in did not finish. Go back to tidy and try again.";

/// One connection: read the request line, check it and answer.
async fn serve(mut stream: TcpStream, state: Arc<str>, tx: mpsc::Sender<Callback>) {
    let Some(target) = tokio::time::timeout(Duration::from_secs(10), read_target(&mut stream))
        .await
        .ok()
        .flatten()
    else {
        return;
    };
    let Ok(url) = reqwest::Url::parse(&format!("http://127.0.0.1{target}")) else {
        let _ = respond(&mut stream, 400, "Bad request.").await;
        return;
    };
    if url.path() != "/auth/callback" {
        let _ = respond(&mut stream, 404, "Not found.").await;
        return;
    }
    let (mut code, mut got_state, mut error) = (None, None, false);
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => got_state = Some(v.into_owned()),
            "error" => error = true,
            _ => {}
        }
    }
    if got_state.as_deref() != Some(&*state) {
        let _ = respond(&mut stream, 400, "Not the sign-in tidy started.").await;
        return;
    }
    if error {
        let _ = tx.send(Callback::Denied).await;
        let _ = respond(&mut stream, 200, PAGE_FAILED).await;
        return;
    }
    let Some(code) = code.filter(|c| !c.is_empty()) else {
        let _ = respond(&mut stream, 400, "No code in the callback.").await;
        return;
    };
    let (reply, answer) = oneshot::channel();
    if tx.send(Callback::Code { code, reply }).await.is_err() {
        return;
    }
    let ok = tokio::time::timeout(Duration::from_secs(60), answer)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false);
    let _ = respond(&mut stream, 200, if ok { PAGE_OK } else { PAGE_FAILED }).await;
}

/// The request target of the first line (`GET <target> HTTP/1.1`), reading at most 8 KiB.
async fn read_target(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while buf.len() < 8192 && !buf.windows(2).any(|w| w == b"\r\n") {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let line_end = buf.windows(2).position(|w| w == b"\r\n")?;
    let line = std::str::from_utf8(&buf[..line_end]).ok()?;
    let mut parts = line.split(' ');
    (parts.next()? == "GET").then_some(())?;
    let target = parts.next()?;
    target.starts_with('/').then(|| target.to_owned())
}

async fn respond(stream: &mut TcpStream, status: u16, text: &str) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        _ => "Bad Request",
    };
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>tidy</title><p style=\"font:16px system-ui;margin:3em\">{text}</p>"
    );
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await?;
    linger(stream).await;
    Ok(())
}

/// How long a connection stays open after the page, for the rest of the browser's request.
const LINGER: Duration = Duration::from_secs(5);

/// Read and drop what the browser still sends, until it closes or [`LINGER`] ends. The server
/// answers after the request line, so the headers after it can be unread or still on their way.
/// A socket closed on unread data answers with a reset, and the browser loses the page.
async fn linger(stream: &mut TcpStream) {
    let mut sink = [0u8; 1024];
    let drain = async { while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {} };
    let _ = tokio::time::timeout(LINGER, drain).await;
}
