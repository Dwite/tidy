//! Shared test support: the Demo phone behind `Device`, a mock Responses server that replays
//! scripted SSE transcripts, and a ready-made chat on both.
//!
//! The transcripts are synthetic: written after the event format Codex CLI's parser reads
//! (`codex-rs/codex-api/src/sse/responses.rs`), not recorded from the live service. No test sends
//! a request to OpenAI. Tokens are made-up strings.
#![allow(dead_code, clippy::unused_async_trait_impl)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use serde_json::{Value, json};
use tidy_chat::{
    Auth, AuthConfig, Chat, ChatConfig, ChatEvent, ChatGptTokens, Credential, MemTokenStore,
    Secret, Turn,
};
use tidy_core::{
    BundleId, Device, DeviceError, DeviceInfo, Looks, PngBytes, RawInventory, RawMessage,
    RawMetrics, RawReply, Transport, Udid,
};
use tidy_engine::{ApprovalQueue, MemStore, ModelTools};
use tidy_sim::{LookupOptions, NoFaults, SimSession};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

// ---- The Demo phone ----

/// The Demo phone of the app (`tidy_sim::fixture::demo_device`) behind the read port. It has no
/// write half: the sim's own log of `setIconState` commands says whether anything was sent.
pub struct DemoPhone {
    sim: Mutex<SimSession<NoFaults>>,
    info: DeviceInfo,
    looks: Looks,
    stall: AtomicBool,
}

impl DemoPhone {
    pub fn new() -> Self {
        let dev = tidy_sim::fixture::demo_device();
        let udid = Udid::parse(dev.udid()).expect("the sim UDID parses");
        Self {
            sim: Mutex::new(SimSession::clean(dev)),
            info: DeviceInfo {
                udid,
                transport: Transport::Usb,
            },
            looks: Looks::new(),
            stall: AtomicBool::new(false),
        }
    }

    fn sim(&self) -> MutexGuard<'_, SimSession<NoFaults>> {
        self.sim.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `setIconState` commands that reached the phone (the sim's own log).
    pub fn sends(&self) -> usize {
        self.sim().sends()
    }

    /// While on, every read hangs: a tool call that never returns.
    pub fn stall(&self, on: bool) {
        self.stall.store(on, Ordering::SeqCst);
    }

    async fn read<T>(
        &self,
        run: impl FnOnce(
            &mut SimSession<NoFaults>,
            tidy_sim::ConnId,
        ) -> Result<T, tidy_sim::SessionError>,
    ) -> Result<T, DeviceError> {
        if self.stall.load(Ordering::SeqCst) {
            return std::future::pending().await;
        }
        let mut sim = self.sim();
        let conn = sim
            .connect()
            .map_err(|e| DeviceError::Transport(tidy_core::Detail::new(e.to_string())))?;
        let got = run(&mut sim, conn);
        sim.close(conn);
        got.map_err(|e| DeviceError::Transport(tidy_core::Detail::new(e.to_string())))
    }
}

impl Device for DemoPhone {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn looks(&self) -> &Looks {
        &self.looks
    }

    async fn identify(&self) -> Result<Udid, DeviceError> {
        Ok(self.info.udid.clone())
    }

    async fn read_icon_state(&self) -> Result<RawReply, DeviceError> {
        let bytes = self.read(SimSession::get_icon_state).await?;
        let r = RawReply::parse(Bytes::from(bytes))
            .map_err(|_| DeviceError::Protocol("not a plist"))?;
        self.looks.saw(&r);
        Ok(r)
    }

    async fn read_inventory(&self) -> Result<RawInventory, DeviceError> {
        let bytes = self
            .read(|s, c| s.lookup(c, &LookupOptions::for_write()))
            .await?;
        let m = RawMessage::parse(Bytes::from(bytes))
            .map_err(|_| DeviceError::Protocol("not a plist"))?;
        RawInventory::new(m.clone(), &m).map_err(DeviceError::Inventory)
    }

    async fn read_metrics(&self) -> Result<RawMetrics, DeviceError> {
        let bytes = self.read(SimSession::metrics).await?;
        let r = RawReply::parse(Bytes::from(bytes))
            .map_err(|_| DeviceError::Protocol("not a plist"))?;
        Ok(RawMetrics::new(r))
    }

    async fn icon_png(&self, _id: &BundleId) -> Result<Option<PngBytes>, DeviceError> {
        Ok(None)
    }

    async fn wallpaper_png(&self) -> Result<Option<PngBytes>, DeviceError> {
        Ok(None)
    }
}

// ---- Tokens ----

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after 1970")
        .as_secs()
}

/// A JWT (unsigned) with the claims tidy reads.
pub fn jwt(exp: u64, account: &str) -> String {
    let h = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let p = URL_SAFE_NO_PAD.encode(
        json!({"exp": exp, "https://api.openai.com/auth": {"chatgpt_account_id": account}})
            .to_string(),
    );
    format!("{h}.{p}.sig")
}

/// ChatGPT tokens that are good for an hour.
pub fn fresh_tokens() -> ChatGptTokens {
    tokens(&jwt(now_secs() + 3600, "acct-test"), "refresh-1")
}

pub fn tokens(access: &str, refresh: &str) -> ChatGptTokens {
    ChatGptTokens {
        access_token: Secret::new(access),
        refresh_token: Secret::new(refresh),
        id_token: None,
        account_id: Some("acct-test".to_owned()),
        expires_at: tidy_chat_exp(access),
    }
}

fn tidy_chat_exp(jwt: &str) -> Option<u64> {
    let payload = jwt.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()?
        .get("exp")?
        .as_u64()
}

// ---- The mock model ----

/// One request the mock saw.
#[derive(Clone, Debug)]
pub struct Seen {
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

impl Seen {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The `input` items.
    pub fn input(&self) -> &[Value] {
        self.body["input"].as_array().map_or(&[], Vec::as_slice)
    }

    /// The `output` of the `function_call_output` for `call_id`.
    pub fn output_of(&self, call_id: &str) -> Option<Value> {
        let item = self
            .input()
            .iter()
            .find(|i| i["type"] == "function_call_output" && i["call_id"] == call_id)?;
        serde_json::from_str(item["output"].as_str()?).ok()
    }
}

/// What the mock answers to one request.
pub type Step = Box<dyn Fn(&Seen) -> ResponseTemplate + Send + Sync>;

pub fn step(f: impl Fn(&Seen) -> ResponseTemplate + Send + Sync + 'static) -> Step {
    Box::new(f)
}

/// Answers request n with step n; after the last step, with a 599.
struct Script {
    steps: Vec<Step>,
    next: AtomicUsize,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Respond for Script {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let seen = Seen {
            headers: req
                .headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
                .collect(),
            body: serde_json::from_slice(&req.body).unwrap_or(Value::Null),
        };
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(seen.clone());
        let n = self.next.fetch_add(1, Ordering::SeqCst);
        match self.steps.get(n) {
            Some(f) => f(&seen),
            None => ResponseTemplate::new(599).set_body_string("the script ran out"),
        }
    }
}

/// A server-sent events body from `(event name, data)` pairs.
pub fn sse_body(events: &[(&str, Value)]) -> String {
    use std::fmt::Write;
    events.iter().fold(String::new(), |mut out, (name, data)| {
        let _ = write!(out, "event: {name}\ndata: {data}\n\n");
        out
    })
}

pub fn sse(events: &[(&str, Value)]) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(sse_body(events), "text/event-stream")
}

/// `response.completed`.
pub fn completed() -> (&'static str, Value) {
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

/// A text answer, in `chunks` of deltas.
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

/// A step that replays a transcript file as one response.
pub fn replay(transcript: &'static str) -> Step {
    step(move |_| ResponseTemplate::new(200).set_body_raw(transcript, "text/event-stream"))
}

pub fn answer(text: &'static str) -> Step {
    step(move |_| sse(&text_events(&[text])))
}

pub fn calls(calls: Vec<(&'static str, &'static str, Value)>) -> Step {
    step(move |_| sse(&call_events(&calls)))
}

pub fn status(code: u16) -> Step {
    step(move |_| ResponseTemplate::new(code).set_body_string("{}"))
}

// ---- The world ----

pub struct World {
    pub server: MockServer,
    pub seen: Arc<Mutex<Vec<Seen>>>,
    pub phone: Arc<DemoPhone>,
    pub queue: ApprovalQueue,
    pub tools: ModelTools<DemoPhone>,
    pub store: Arc<MemTokenStore>,
    pub auth: Auth,
    pub chat: Chat<DemoPhone>,
}

impl World {
    /// The credential the store holds now.
    pub fn credential(&self) -> Credential {
        tidy_chat::TokenStore::load(&*self.store)
            .expect("the store reads")
            .expect("a credential")
    }

    pub fn requests(&self) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

pub fn auth_config(server: &MockServer) -> AuthConfig {
    AuthConfig {
        issuer: server.uri(),
        callback_ports: vec![0],
        token_timeout: Duration::from_secs(5),
        sign_in_timeout: Duration::from_secs(10),
        connect_timeout: Duration::from_secs(5),
        ..AuthConfig::default()
    }
}

pub fn chat_config(server: &MockServer) -> ChatConfig {
    let mut cfg = ChatConfig::new("test-model");
    cfg.chatgpt_base_url = server.uri();
    cfg.api_base_url = format!("{}/api", server.uri());
    cfg.limits.backoff_base = Duration::from_millis(1);
    cfg.limits.backoff_max = Duration::from_millis(5);
    cfg.limits.request_timeout = Duration::from_secs(5);
    cfg.limits.stream_idle_timeout = Duration::from_secs(5);
    cfg.limits.tool_timeout = Duration::from_secs(5);
    cfg
}

/// A chat on the Demo phone, a store holding `credential` and a server that answers each
/// `/responses` request with the next of `steps`.
pub async fn world_with(
    steps: Vec<Step>,
    credential: Option<Credential>,
    tweak: impl FnOnce(&mut ChatConfig),
) -> World {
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
    let phone = Arc::new(DemoPhone::new());
    let queue = ApprovalQueue::default();
    let tools = ModelTools::new(Arc::clone(&phone), Arc::new(MemStore::new()), queue.clone());
    let store = Arc::new(credential.map_or_else(MemTokenStore::new, MemTokenStore::with));
    let auth = Auth::new(store.clone(), auth_config(&server)).expect("the client builds");
    let mut cfg = chat_config(&server);
    tweak(&mut cfg);
    let chat = Chat::new(tools.clone(), auth.clone(), cfg);
    World {
        server,
        seen,
        phone,
        queue,
        tools,
        store,
        auth,
        chat,
    }
}

pub async fn world(steps: Vec<Step>) -> World {
    world_with(steps, Some(Credential::ChatGpt(fresh_tokens())), |_| {}).await
}

/// Every event of a turn, in order. Fails the test when it takes longer than 20 seconds.
pub async fn collect(mut turn: Turn) -> Vec<ChatEvent> {
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(ev) = turn.next().await {
            out.push(ev);
        }
    })
    .await
    .expect("the turn ends");
    out
}

pub async fn run(world: &World, text: &str) -> Vec<ChatEvent> {
    collect(world.chat.send(text)).await
}
