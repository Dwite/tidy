//! A mock ChatGPT for the app's chat tests: a local server that replays scripted Responses
//! streams and serves the token endpoint. No test reaches OpenAI. The streams are synthetic,
//! written after the event shapes `tidy-chat`'s own tests use; the tokens are made-up strings.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use tidy_app::chat::ChatSetup;
use tidy_chat::{
    AuthConfig, ChatConfig, ChatGptTokens, Credential, MemTokenStore, Secret, TokenStore,
};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after 1970")
        .as_secs()
}

/// An unsigned JWT with the claims tidy reads.
pub fn jwt(exp: u64, account: &str) -> String {
    let h = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let p = URL_SAFE_NO_PAD.encode(
        json!({"exp": exp, "https://api.openai.com/auth": {"chatgpt_account_id": account}})
            .to_string(),
    );
    format!("{h}.{p}.sig")
}

/// Made-up ChatGPT tokens, good for an hour.
pub fn fresh_tokens() -> ChatGptTokens {
    let exp = now_secs() + 3600;
    ChatGptTokens {
        access_token: Secret::new(jwt(exp, "acct-test")),
        refresh_token: Secret::new("refresh-1"),
        id_token: None,
        account_id: Some("acct-test".to_owned()),
        expires_at: Some(exp),
    }
}

/// One request the mock model saw.
#[derive(Clone, Debug)]
pub struct Seen {
    pub body: Value,
    pub authorization: Option<String>,
}

impl Seen {
    pub fn input(&self) -> &[Value] {
        self.body["input"].as_array().map_or(&[], Vec::as_slice)
    }

    /// The parsed `output` of the `function_call_output` for `call_id`.
    pub fn output_of(&self, call_id: &str) -> Option<Value> {
        let item = self
            .input()
            .iter()
            .find(|i| i["type"] == "function_call_output" && i["call_id"] == call_id)?;
        serde_json::from_str(item["output"].as_str()?).ok()
    }
}

/// What the model answers to one request.
pub type Step = Box<dyn Fn(&Seen) -> ResponseTemplate + Send + Sync>;

pub fn step(f: impl Fn(&Seen) -> ResponseTemplate + Send + Sync + 'static) -> Step {
    Box::new(f)
}

struct Script {
    steps: Vec<Step>,
    next: AtomicUsize,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Respond for Script {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let seen = Seen {
            body: serde_json::from_slice(&req.body).unwrap_or(Value::Null),
            authorization: req
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
        };
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(seen.clone());
        match self.steps.get(self.next.fetch_add(1, Ordering::SeqCst)) {
            Some(f) => f(&seen),
            None => ResponseTemplate::new(599).set_body_string("the script ran out"),
        }
    }
}

pub fn sse(events: &[(&str, Value)]) -> ResponseTemplate {
    use std::fmt::Write;
    let body = events.iter().fold(String::new(), |mut out, (name, data)| {
        let _ = write!(out, "event: {name}\ndata: {data}\n\n");
        out
    });
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

fn completed() -> (&'static str, Value) {
    (
        "response.completed",
        json!({"type": "response.completed", "response": {"id": "resp_1", "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}),
    )
}

#[allow(clippy::needless_pass_by_value)]
fn item_done(item: Value) -> (&'static str, Value) {
    (
        "response.output_item.done",
        json!({"type": "response.output_item.done", "item": item}),
    )
}

/// A text answer, as these deltas.
pub fn text_events(chunks: &[&str]) -> Vec<(&'static str, Value)> {
    let mut v: Vec<_> = chunks
        .iter()
        .map(|c| {
            (
                "response.output_text.delta",
                json!({"type": "response.output_text.delta", "delta": c}),
            )
        })
        .collect();
    v.push(item_done(json!({
        "id": "msg_1", "type": "message", "status": "completed", "role": "assistant",
        "content": [{"type": "output_text", "text": chunks.concat()}]
    })));
    v.push(completed());
    v
}

/// A response that calls tools: `(call_id, name, arguments)`.
pub fn call_events(calls: &[(&str, &str, Value)]) -> Vec<(&'static str, Value)> {
    let mut v: Vec<_> = calls
        .iter()
        .map(|(id, name, args)| {
            item_done(json!({
                "id": format!("fc_{id}"), "type": "function_call", "status": "completed",
                "call_id": id, "name": name, "arguments": args.to_string()
            }))
        })
        .collect();
    v.push(completed());
    v
}

pub fn answer(text: &'static str) -> Step {
    step(move |_| sse(&text_events(&[text])))
}

pub fn answer_in(chunks: &'static [&'static str]) -> Step {
    step(move |_| sse(&text_events(chunks)))
}

pub fn calls(calls: Vec<(&'static str, &'static str, Value)>) -> Step {
    step(move |_| sse(&call_events(&calls)))
}

/// The mock service: a model that follows a script, and the token endpoint.
pub struct Mocked {
    pub server: MockServer,
    pub seen: Arc<Mutex<Vec<Seen>>>,
}

fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(f)
}

impl Mocked {
    /// A server whose `/responses` answers request n with step n.
    pub fn new(steps: Vec<Step>) -> Self {
        block_on(async {
            let server = MockServer::start().await;
            let seen = Arc::new(Mutex::new(Vec::new()));
            Mock::given(method("POST"))
                .and(path_regex(r"/responses$"))
                .respond_with(Script {
                    steps,
                    next: AtomicUsize::new(0),
                    seen: Arc::clone(&seen),
                })
                .mount(&server)
                .await;
            let exp = now_secs() + 3600;
            Mock::given(method("POST"))
                .and(path("/oauth/token"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "access_token": jwt(exp, "acct-from-access"),
                    "refresh_token": "refresh-from-exchange",
                    "id_token": jwt(exp, "acct-from-id"),
                })))
                .mount(&server)
                .await;
            Self { server, seen }
        })
    }

    pub fn requests(&self) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn auth_config(&self) -> AuthConfig {
        AuthConfig {
            issuer: self.server.uri(),
            callback_ports: vec![0],
            token_timeout: Duration::from_secs(5),
            sign_in_timeout: Duration::from_secs(20),
            connect_timeout: Duration::from_secs(5),
            ..AuthConfig::default()
        }
    }

    fn chat_config(&self) -> ChatConfig {
        let mut cfg = ChatConfig::new("test-model");
        cfg.chatgpt_base_url = self.server.uri();
        cfg.api_base_url = format!("{}/api", self.server.uri());
        cfg.limits.backoff_base = Duration::from_millis(1);
        cfg.limits.backoff_max = Duration::from_millis(5);
        cfg.limits.request_timeout = Duration::from_secs(5);
        cfg.limits.stream_idle_timeout = Duration::from_secs(5);
        cfg.limits.tool_timeout = Duration::from_secs(5);
        cfg
    }

    /// Nobody signed in.
    pub fn signed_out(&self) -> ChatSetup {
        ChatSetup::in_memory(self.auth_config(), self.chat_config())
    }

    /// Signed in with made-up tokens.
    pub fn signed_in(&self) -> ChatSetup {
        self.signed_in_at(&self.server.uri())
    }

    /// Signed in, with the model at `base` instead of the mock server (a [`Hold`]).
    pub fn signed_in_at(&self, base: &str) -> ChatSetup {
        let store = MemTokenStore::new();
        store
            .save(&Credential::ChatGpt(fresh_tokens()))
            .expect("the memory store saves");
        let mut chat = self.chat_config();
        base.clone_into(&mut chat.chatgpt_base_url);
        ChatSetup {
            store: Arc::new(store),
            auth: self.auth_config(),
            chat,
        }
    }
}

/// A query parameter of `url`, percent-decoded.
pub fn param(url: &str, key: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| decode(v))
    })
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
        } else if b[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The browser, playing the redirect: a plain GET to the loopback address. The status line.
pub fn browse(url: &str) -> String {
    use std::io::{Read, Write};
    let rest = url.strip_prefix("http://").expect("a loopback URL");
    let (host, path) = rest.split_once('/').expect("a path");
    let mut stream = std::net::TcpStream::connect(host).expect("the callback server listens");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("a timeout");
    write!(
        stream,
        "GET /{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .expect("a request");
    let mut reply = String::new();
    let _ = stream.read_to_string(&mut reply);
    reply.lines().next().unwrap_or("").to_owned()
}

/// A model that streams its first words and then waits: the panel can be looked at mid-answer.
/// One response per request; it answers the first request this way and closes.
pub struct Hold {
    pub base: String,
    release: std::sync::mpsc::Sender<()>,
}

fn sse_text(events: &[(&str, Value)]) -> String {
    use std::fmt::Write;
    events.iter().fold(String::new(), |mut out, (name, data)| {
        let _ = write!(out, "event: {name}\ndata: {data}\n\n");
        out
    })
}

impl Hold {
    /// Streams `first` at once, and `rest` (then the end of the response) after [`Hold::release`].
    pub fn start(first: &'static [&'static str], rest: &'static [&'static str]) -> Self {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let base = format!("http://{}", listener.local_addr().expect("an address"));
        let (release, gate) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // The request: headers, then a body of the length they name.
            let mut got = Vec::new();
            let mut chunk = [0u8; 4096];
            let (mut head_end, mut body_len) = (None, 0usize);
            loop {
                if head_end.is_none()
                    && let Some(at) = got.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    head_end = Some(at + 4);
                    let head = String::from_utf8_lossy(&got[..at]).to_lowercase();
                    body_len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                }
                if head_end.is_some_and(|h| got.len() >= h + body_len) {
                    break;
                }
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => got.extend_from_slice(&chunk[..n]),
                }
            }
            let deltas = |chunks: &[&str]| -> Vec<(&str, Value)> {
                chunks
                    .iter()
                    .map(|c| {
                        (
                            "response.output_text.delta",
                            json!({"type": "response.output_text.delta", "delta": c}),
                        )
                    })
                    .collect()
            };
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            let _ = stream.write_all(sse_text(&deltas(first)).as_bytes());
            let _ = stream.flush();
            if gate.recv().is_err() {
                return;
            }
            let mut tail = deltas(rest);
            let whole = [first.concat(), rest.concat()].concat();
            tail.push(item_done(json!({
                "id": "msg_1", "type": "message", "status": "completed", "role": "assistant",
                "content": [{"type": "output_text", "text": whole}]
            })));
            tail.push(completed());
            let _ = stream.write_all(sse_text(&tail).as_bytes());
            let _ = stream.flush();
        });
        Self { base, release }
    }

    /// Let the rest of the answer through.
    pub fn release(&self) {
        let _ = self.release.send(());
    }
}
