//! The "Sign in with ChatGPT" flow against a mock authorization server: the browser is played by
//! a plain HTTP client that follows the loopback redirect. Nothing here reaches OpenAI, and live
//! sign-in is untested.

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::json;
use tidy_chat::{
    Auth, AuthConfig, AuthError, CancellationToken, Credential, MemTokenStore, Pkce, SignIn,
    SignedIn, TokenStore,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The token endpoint: records each form and checks the PKCE proof against the challenge the
/// authorization URL carried.
struct TokenEndpoint {
    challenge: Mutex<Option<String>>,
    forms: Mutex<Vec<BTreeMap<String, String>>>,
    status: AtomicUsize,
}

struct Endpoint(Arc<TokenEndpoint>);

impl Respond for Endpoint {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let this = &self.0;
        let form: BTreeMap<String, String> = url_pairs(&String::from_utf8_lossy(&req.body))
            .into_iter()
            .collect();
        this.forms
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(form.clone());
        let status = u16::try_from(this.status.load(Ordering::SeqCst)).unwrap();
        if status != 200 {
            return ResponseTemplate::new(status).set_body_json(json!({"error": "invalid_grant"}));
        }
        let verifier = form.get("code_verifier").map_or("", String::as_str);
        let want = this
            .challenge
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let proof_ok =
            Pkce::from_verifier(verifier).is_ok_and(|p| Some(p.challenge().to_owned()) == want);
        if form.get("grant_type").map(String::as_str) != Some("authorization_code") || !proof_ok {
            return ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"}));
        }
        let exp = common::now_secs() + 3600;
        ResponseTemplate::new(200).set_body_json(json!({
            "access_token": common::jwt(exp, "acct-from-access"),
            "refresh_token": "refresh-from-exchange",
            "id_token": common::jwt(exp, "acct-from-id"),
        }))
    }
}

fn url_pairs(body: &str) -> Vec<(String, String)> {
    reqwest::Url::parse(&format!("http://x/?{body}"))
        .map(|u| {
            u.query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        })
        .unwrap_or_default()
}

struct Rig {
    server: MockServer,
    endpoint: Arc<TokenEndpoint>,
    store: Arc<MemTokenStore>,
    auth: Auth,
}

async fn rig_with(tweak: impl FnOnce(&mut AuthConfig)) -> Rig {
    let server = MockServer::start().await;
    let endpoint = Arc::new(TokenEndpoint {
        challenge: Mutex::new(None),
        forms: Mutex::new(Vec::new()),
        status: AtomicUsize::new(200),
    });
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(Endpoint(Arc::clone(&endpoint)))
        .mount(&server)
        .await;
    let store = Arc::new(MemTokenStore::new());
    let mut cfg = common::auth_config(&server);
    tweak(&mut cfg);
    let auth = Auth::new(store.clone(), cfg).expect("the client builds");
    Rig {
        server,
        endpoint,
        store,
        auth,
    }
}

async fn rig() -> Rig {
    rig_with(|_| {}).await
}

fn params(url: &str) -> BTreeMap<String, String> {
    reqwest::Url::parse(url)
        .expect("a URL")
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// The browser: GET the loopback address with `query`; the status and the page.
async fn browse(redirect_uri: &str, query: &str) -> (u16, String) {
    let r = reqwest::get(format!("{redirect_uri}{query}"))
        .await
        .expect("the loopback server answers");
    (r.status().as_u16(), r.text().await.unwrap_or_default())
}

fn start(r: &Rig, s: SignIn) -> tokio::task::JoinHandle<Result<SignedIn, AuthError>> {
    *r.endpoint.challenge.lock().unwrap() = params(s.auth_url()).get("code_challenge").cloned();
    tokio::spawn(async move { s.finish(&CancellationToken::new()).await })
}

#[tokio::test]
async fn the_authorization_url_carries_what_codex_cli_sends() {
    let r = rig().await;
    let s = r.auth.begin_sign_in().await.expect("binds a port");
    let url = reqwest::Url::parse(s.auth_url()).unwrap();
    assert_eq!(url.origin().ascii_serialization(), r.server.uri());
    assert_eq!(url.path(), "/oauth/authorize");
    let p = params(s.auth_url());
    assert_eq!(p["response_type"], "code");
    assert_eq!(p["client_id"], tidy_chat::CODEX_CLIENT_ID);
    assert_eq!(p["code_challenge_method"], "S256");
    assert_eq!(p["code_challenge"].len(), 43);
    assert!(p["state"].len() >= 43);
    assert_eq!(p["redirect_uri"], s.redirect_uri());
    assert!(
        s.redirect_uri().starts_with("http://127.0.0.1:")
            && s.redirect_uri().ends_with("/auth/callback"),
        "loopback by IP, as RFC 8252 asks and Codex does"
    );
    assert_eq!(p["id_token_add_organizations"], "true");
    assert_eq!(p["codex_cli_simplified_flow"], "true");
    assert_eq!(p["originator"], "tidy");
    for scope in ["openid", "email", "offline_access"] {
        assert!(p["scope"].split(' ').any(|s| s == scope), "{scope}");
    }
}

#[tokio::test]
async fn the_default_ports_are_codexs_registered_pair() {
    assert_eq!(AuthConfig::default().callback_ports, [1455, 1457]);
    assert_eq!(AuthConfig::default().issuer, "https://auth.openai.com");
    assert_eq!(tidy_chat::CODEX_CLIENT_ID, "app_EMoamEEZ73f0CkXaXp7hrann");
}

#[tokio::test]
async fn a_full_sign_in_stores_tokens_and_the_account() {
    let r = rig().await;
    let s = r.auth.begin_sign_in().await.unwrap();
    let state = params(s.auth_url())["state"].clone();
    let redirect = s.redirect_uri().to_owned();
    let wait = start(&r, s);
    let (code, page) = browse(&redirect, &format!("?code=the-code&state={state}")).await;
    assert_eq!(code, 200);
    assert!(page.contains("Signed in"), "{page}");
    assert_eq!(wait.await.unwrap(), Ok(SignedIn::ChatGpt));
    // The exchange sent the code, the redirect and a verifier that matches the challenge
    // (the endpoint refuses anything else).
    let forms = r.endpoint.forms.lock().unwrap().clone();
    assert_eq!(forms.len(), 1);
    assert_eq!(forms[0]["code"], "the-code");
    assert_eq!(forms[0]["redirect_uri"], redirect);
    assert_eq!(forms[0]["client_id"], tidy_chat::CODEX_CLIENT_ID);
    let Some(Credential::ChatGpt(t)) = r.store.load().unwrap() else {
        panic!("a ChatGPT credential")
    };
    assert_eq!(t.refresh_token.expose(), "refresh-from-exchange");
    assert_eq!(
        t.account_id.as_deref(),
        Some("acct-from-id"),
        "the ID token's claim first"
    );
    assert!(t.expires_at.is_some_and(|e| e > common::now_secs()));
    assert_eq!(r.auth.status().await.unwrap(), SignedIn::ChatGpt);
}

#[tokio::test]
async fn a_callback_with_the_wrong_state_is_refused_and_the_wait_goes_on() {
    let r = rig().await;
    let s = r.auth.begin_sign_in().await.unwrap();
    let state = params(s.auth_url())["state"].clone();
    let redirect = s.redirect_uri().to_owned();
    let wait = start(&r, s);
    let (code, _) = browse(&redirect, "?code=evil&state=not-ours").await;
    assert_eq!(code, 400);
    let (code, _) = browse(&redirect, "?code=evil").await;
    assert_eq!(code, 400, "no state at all");
    let other = reqwest::get(redirect.replace("/auth/callback", "/other"))
        .await
        .unwrap();
    assert_eq!(other.status().as_u16(), 404);
    assert!(
        !wait.is_finished(),
        "a stranger's request does not end the sign-in"
    );
    assert!(
        r.endpoint.forms.lock().unwrap().is_empty(),
        "nothing was exchanged"
    );
    browse(&redirect, &format!("?code=good&state={state}")).await;
    assert_eq!(wait.await.unwrap(), Ok(SignedIn::ChatGpt));
}

#[tokio::test]
async fn a_denial_in_the_browser_ends_the_sign_in() {
    let r = rig().await;
    let s = r.auth.begin_sign_in().await.unwrap();
    let state = params(s.auth_url())["state"].clone();
    let redirect = s.redirect_uri().to_owned();
    let wait = start(&r, s);
    browse(&redirect, &format!("?error=access_denied&state={state}")).await;
    assert_eq!(wait.await.unwrap(), Err(AuthError::Denied));
    assert_eq!(r.store.load().unwrap(), None);
}

#[tokio::test]
async fn a_refused_code_is_a_failed_sign_in_and_the_page_says_so() {
    let r = rig().await;
    r.endpoint.status.store(400, Ordering::SeqCst);
    let s = r.auth.begin_sign_in().await.unwrap();
    let state = params(s.auth_url())["state"].clone();
    let redirect = s.redirect_uri().to_owned();
    let wait = start(&r, s);
    let (_, page) = browse(&redirect, &format!("?code=c&state={state}")).await;
    assert!(page.contains("did not finish"), "{page}");
    assert_eq!(wait.await.unwrap(), Err(AuthError::SignInRequired));
    assert_eq!(r.store.load().unwrap(), None);
}

#[tokio::test]
async fn the_wait_ends_on_cancel_and_on_the_timeout() {
    let r = rig().await;
    let s = r.auth.begin_sign_in().await.unwrap();
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        token.cancel();
    });
    assert_eq!(s.finish(&cancel).await, Err(AuthError::Cancelled));

    let r = rig_with(|c| c.sign_in_timeout = Duration::from_millis(100)).await;
    let s = r.auth.begin_sign_in().await.unwrap();
    assert_eq!(
        s.finish(&CancellationToken::new()).await,
        Err(AuthError::TimedOut)
    );
}

#[tokio::test]
async fn a_blank_connection_does_not_stall_the_real_callback() {
    // Browsers open speculative connections that send nothing.
    let r = rig().await;
    let s = r.auth.begin_sign_in().await.unwrap();
    let state = params(s.auth_url())["state"].clone();
    let redirect = s.redirect_uri().to_owned();
    let port = reqwest::Url::parse(&redirect).unwrap().port().unwrap();
    let wait = start(&r, s);
    let _idle = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    browse(&redirect, &format!("?code=c&state={state}")).await;
    assert_eq!(wait.await.unwrap(), Ok(SignedIn::ChatGpt));
}

/// The browser, by hand: a connection to the loopback port of `redirect`.
async fn connect(redirect: &str) -> TcpStream {
    let port = reqwest::Url::parse(redirect).unwrap().port().unwrap();
    TcpStream::connect(("127.0.0.1", port)).await.unwrap()
}

/// The answer of the server, until it closes: the status line and the page.
async fn page(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).await?;
    Ok(String::from_utf8_lossy(&reply).into_owned())
}

#[tokio::test]
async fn the_page_reaches_a_browser_that_is_still_sending_its_headers() {
    // The server answers after the request line. A browser that sends its headers later must
    // not find the connection reset: its next write would fail, and the page would be lost.
    let r = rig().await;
    let s = r.auth.begin_sign_in().await.unwrap();
    let state = params(s.auth_url())["state"].clone();
    let redirect = s.redirect_uri().to_owned();
    let wait = start(&r, s);
    let mut stream = connect(&redirect).await;
    let line = format!("GET /auth/callback?code=c&state={state} HTTP/1.1\r\n");
    stream.write_all(line.as_bytes()).await.unwrap();
    assert_eq!(wait.await.unwrap(), Ok(SignedIn::ChatGpt));
    tokio::time::sleep(Duration::from_millis(100)).await;
    for part in ["Host: 127.0.0.1\r\nConnection: close\r\n", "\r\n"] {
        stream
            .write_all(part.as_bytes())
            .await
            .expect("the request");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let reply = page(&mut stream).await.expect("the page");
    assert!(reply.starts_with("HTTP/1.1 200 OK"), "{reply}");
    assert!(reply.contains("Signed in"), "{reply}");
}

#[tokio::test]
async fn the_page_reaches_a_browser_that_sends_long_headers() {
    // Cookies of other local servers on 127.0.0.1 make a request head of many kilobytes, more
    // than the server reads. Unread bytes at the close must not reset the connection either.
    let r = rig().await;
    let s = r.auth.begin_sign_in().await.unwrap();
    let state = params(s.auth_url())["state"].clone();
    let redirect = s.redirect_uri().to_owned();
    let wait = start(&r, s);
    let mut stream = connect(&redirect).await;
    let cookie = "c".repeat(16 * 1024);
    let request = format!(
        "GET /auth/callback?code=c&state={state} HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: x={cookie}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    assert_eq!(wait.await.unwrap(), Ok(SignedIn::ChatGpt));
    // The browser reads the page a moment later.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let reply = page(&mut stream).await.expect("the page");
    assert!(reply.starts_with("HTTP/1.1 200 OK"), "{reply}");
    assert!(reply.contains("Signed in"), "{reply}");
}

#[tokio::test]
async fn no_free_callback_port_is_an_error() {
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    let r = rig_with(move |c| c.callback_ports = vec![port]).await;
    assert_eq!(r.auth.begin_sign_in().await.unwrap_err(), AuthError::NoPort);
}

#[tokio::test]
async fn the_second_port_is_the_fallback() {
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = held.local_addr().unwrap().port();
    let r = rig_with(move |c| c.callback_ports = vec![busy, 0]).await;
    let s = r.auth.begin_sign_in().await.unwrap();
    assert!(!s.redirect_uri().contains(&format!(":{busy}/")));
}

#[tokio::test]
async fn an_api_key_is_the_fallback_credential() {
    let r = rig().await;
    assert_eq!(r.auth.status().await.unwrap(), SignedIn::No);
    for bad in ["", "   ", "sk with space", "sk-\nnewline"] {
        assert_eq!(
            r.auth.set_api_key(bad).await,
            Err(AuthError::BadApiKey),
            "{bad:?}"
        );
    }
    r.auth.set_api_key("  sk-abc123 \n").await.unwrap();
    assert_eq!(r.auth.status().await.unwrap(), SignedIn::ApiKey);
    let b = r.auth.bearer().await.unwrap();
    assert_eq!(b.kind(), SignedIn::ApiKey);
    // An API key does not refresh.
    assert_eq!(
        r.auth.refresh_after_unauthorized(&b).await.unwrap_err(),
        AuthError::SignInRequired
    );
    r.auth.sign_out().await.unwrap();
    assert_eq!(r.auth.status().await.unwrap(), SignedIn::No);
    r.auth.sign_out().await.unwrap();
    assert_eq!(
        r.auth.bearer().await.unwrap_err(),
        AuthError::SignInRequired
    );
}
