//! Shared test support for the approval flow: the Demo phone with both halves (read for the model
//! side, read and write for the human side), a temp directory both queues share, and an MCP
//! client wired to the model side over an in-process pipe.
//!
//! Two handles stand for two processes: each side opens its own `ApprovalQueue` on the same
//! directory, so nothing but the files passes between them.
#![allow(dead_code, clippy::unused_async_trait_impl)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tidy_approve::{ApproveError, Confirm, Review};
use tidy_core::{
    BundleId, Device, DeviceError, DeviceInfo, Looks, PngBytes, RawInventory, RawMessage,
    RawMetrics, RawReply, Transport, Udid,
};
use tidy_engine::tools::WriteSettings;
use tidy_engine::{
    ApprovalQueue, HumanTools, MemBackups, MemStore, ModelTools, SendError, WriteDevice,
};
use tidy_mcp::TidyMcp;
use tidy_sim::{LookupOptions, NoFaults, SbState, SimSession};

/// The Demo phone (`tidy_sim::fixture::demo_device`), read and write, as the app's Demo mode
/// runs it. The sim's own log of `setIconState` commands counts what reached it.
pub struct Phone {
    sim: Mutex<SimSession<NoFaults>>,
    info: DeviceInfo,
    looks: Looks,
}

impl Phone {
    /// The Demo phone with each widget on a page of its own: validation refuses a page with a
    /// widget beside any other item (K8), so this is the Demo that takes a write. The profile and
    /// the apps are the Demo's.
    pub fn demo() -> Self {
        let demo = tidy_sim::fixture::demo_device();
        let state = widgets_alone(demo.state().clone());
        let dev = tidy_sim::SimDevice::new(state, demo.quirks().clone());
        let udid = Udid::parse(dev.udid()).expect("the sim UDID parses");
        Self {
            sim: Mutex::new(SimSession::clean(dev)),
            info: DeviceInfo {
                udid,
                transport: Transport::Usb,
            },
            looks: Looks::new(),
        }
    }

    pub fn sim(&self) -> MutexGuard<'_, SimSession<NoFaults>> {
        self.sim.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `setIconState` commands that reached the phone.
    pub fn sends(&self) -> usize {
        self.sim().sends()
    }

    /// The app ids of each page, as the sim holds them: read with the sim's model only.
    pub fn pages(&self) -> Vec<Vec<String>> {
        self.sim().device().state().page_ids()
    }

    /// Another writer changes the phone behind tidy's back.
    pub fn edit(&self, f: impl FnOnce(&mut SbState)) {
        f(self.sim().device_mut().state_mut());
        self.looks.saw_other();
    }

    fn read<T>(
        &self,
        run: impl FnOnce(
            &mut SimSession<NoFaults>,
            tidy_sim::ConnId,
        ) -> Result<T, tidy_sim::SessionError>,
    ) -> Result<T, DeviceError> {
        let mut sim = self.sim();
        let conn = sim.connect().map_err(transport)?;
        let got = run(&mut sim, conn);
        sim.close(conn);
        got.map_err(transport)
    }
}

/// `state` with each widget-like item on a page of its own, after the page it was on.
fn widgets_alone(mut state: SbState) -> SbState {
    let mut pages = Vec::new();
    for mut page in std::mem::take(&mut state.pages) {
        let (widgets, rest): (Vec<tidy_sim::Slot>, Vec<tidy_sim::Slot>) =
            page.slots.into_iter().partition(|s| s.icon.is_widget());
        page.slots = rest;
        page.pins
            .retain(|id, _| page.slots.iter().any(|s| &s.icon.id == id));
        if !page.slots.is_empty() {
            pages.push(page);
        }
        for w in widgets {
            pages.push(tidy_sim::fixture::packed_page(&mut state, vec![w.icon]));
        }
    }
    state.pages = pages;
    state
}

fn transport(e: impl std::fmt::Display) -> DeviceError {
    DeviceError::Transport(tidy_core::Detail::new(e.to_string()))
}

impl Device for Phone {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn looks(&self) -> &Looks {
        &self.looks
    }

    async fn identify(&self) -> Result<Udid, DeviceError> {
        self.looks.saw_other();
        Ok(self.info.udid.clone())
    }

    async fn read_icon_state(&self) -> Result<RawReply, DeviceError> {
        let bytes = self.read(SimSession::get_icon_state)?;
        let r = RawReply::parse(Bytes::from(bytes))
            .map_err(|_| DeviceError::Protocol("not a plist"))?;
        self.looks.saw(&r);
        Ok(r)
    }

    async fn read_inventory(&self) -> Result<RawInventory, DeviceError> {
        self.looks.saw_other();
        let bytes = self.read(|s, c| s.lookup(c, &LookupOptions::for_write()))?;
        let m = RawMessage::parse(Bytes::from(bytes))
            .map_err(|_| DeviceError::Protocol("not a plist"))?;
        RawInventory::new(m.clone(), &m).map_err(DeviceError::Inventory)
    }

    async fn read_metrics(&self) -> Result<RawMetrics, DeviceError> {
        self.looks.saw_other();
        let bytes = self.read(SimSession::metrics)?;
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

impl WriteDevice for Phone {
    async fn send_icon_state(
        &self,
        framed: &Bytes,
        _reply_wait: Duration,
    ) -> Result<Option<Bytes>, SendError> {
        let mut sim = self.sim();
        let conn = sim
            .connect()
            .map_err(|e| SendError::NotSent(transport(e)))?;
        self.looks.saw_other();
        let sent = sim.set_icon_state(conn, framed);
        if let Err(e) = sent {
            return Err(SendError::Uncertain(transport(e)));
        }
        let reply = sim.wait_reply(conn, 3);
        sim.close(conn);
        match reply {
            Ok(r) => Ok(r.map(Bytes::from)),
            Err(e) => Err(SendError::Uncertain(transport(e))),
        }
    }

    async fn reopen(&self) -> Result<Udid, DeviceError> {
        self.looks.saw_other();
        let u = self.sim().reopen().map_err(transport)?;
        Udid::parse(&u).map_err(|_| DeviceError::Protocol("bad udid"))
    }
}

/// The app the write tests move.
pub const CALC: &str = "app.tidy.demo.calc";

/// A fresh directory under the system temp folder, removed on drop.
pub struct TempDir(pub std::path::PathBuf);

impl TempDir {
    pub fn new(what: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "tidy-{what}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&p).expect("a temp dir");
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub type Human = HumanTools<Phone, MemBackups, MemStore>;

/// Both sides of one phone, as two processes would hold them: the model side behind an MCP
/// client, the human side as `HumanTools`, each with its own queue handle on one directory.
pub struct World {
    pub dir: TempDir,
    pub phone: Arc<Phone>,
    pub model: ModelTools<Phone>,
    pub client: RunningService<RoleClient, ()>,
    pub human: Human,
}

pub const TTL: Duration = Duration::from_mins(10);

impl World {
    pub async fn new() -> Self {
        let dir = TempDir::new("approve");
        let phone = Arc::new(Phone::demo());
        let model = ModelTools::new(
            Arc::clone(&phone),
            Arc::new(MemStore::new()),
            ApprovalQueue::open(&dir.0, TTL).expect("the model side opens the queue"),
        );
        let client = connect(model.clone()).await;
        let human = HumanTools::new(
            Arc::clone(&phone),
            MemBackups::new(),
            Arc::new(MemStore::new()),
            ApprovalQueue::open(&dir.0, TTL).expect("the human side opens the queue"),
            WriteSettings {
                reply_wait: Duration::from_secs(3),
                ..WriteSettings::default()
            },
        );
        Self {
            dir,
            phone,
            model,
            client,
            human,
        }
    }

    pub async fn call(&self, name: &'static str, args: Value) -> CallToolResult {
        call(&self.client, name, args).await
    }

    /// Read the layout and plan one move of [`CALC`] to the front of its page, through the MCP
    /// client, then ask for a human. Returns the request id.
    pub async fn request_move(&self) -> String {
        let layout = self.call("read_layout", json!({})).await;
        let layout = ok(&layout);
        let base = layout["base"].as_str().expect("a base").to_owned();
        let page = layout["pages"]
            .as_array()
            .expect("pages")
            .iter()
            .find(|p| {
                p["items"]
                    .as_array()
                    .is_some_and(|i| i.iter().any(|i| i["id"] == CALC))
            })
            .map(|p| p["page"].clone())
            .expect("the app is on a page");
        let proposed = self
            .call(
                "propose",
                json!({"base": base, "ops": [
                    {"op": "move", "item": CALC, "to": {"at": "page", "page": page, "position": 1}}
                ]}),
            )
            .await;
        let proposal = ok(&proposed)["proposal"]
            .as_str()
            .expect("an id")
            .to_owned();
        let requested = self
            .call("request_apply", json!({"proposal": proposal}))
            .await;
        let ok = ok(&requested);
        assert_eq!(ok["state"], json!({"state": "pending"}));
        ok["request"].as_str().expect("a request id").to_owned()
    }

    /// The state of a request as the model sees it through MCP.
    pub async fn state(&self, request: &str) -> Value {
        let r = self
            .call("request_status", json!({"request": request}))
            .await;
        ok(&r)["state"].clone()
    }

    /// The page [`CALC`] is on, as the sim holds it.
    pub fn calc_page(&self) -> Vec<String> {
        self.phone
            .pages()
            .into_iter()
            .find(|p| p.iter().any(|i| i == CALC))
            .expect("the app is on a page")
    }
}

/// An MCP client connected to a [`TidyMcp`] over `tools` through an in-process pipe.
pub async fn connect(tools: ModelTools<Phone>) -> RunningService<RoleClient, ()> {
    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let _ = TidyMcp::new(tools).serve(server_io).await;
    });
    ().serve(client_io).await.expect("the client starts")
}

/// Call a tool and give its result, panicking on a protocol error.
pub async fn call(
    client: &RunningService<RoleClient, ()>,
    name: &'static str,
    args: Value,
) -> CallToolResult {
    let mut p = CallToolRequestParams::new(name);
    if let Value::Object(m) = args {
        p = p.with_arguments(m);
    }
    client.call_tool(p).await.expect("the call is answered")
}

/// The structured content of a successful result.
pub fn ok(r: &CallToolResult) -> &Value {
    assert_ne!(r.is_error, Some(true), "the call failed: {r:?}");
    r.structured_content.as_ref().expect("structured content")
}

/// A human who answers as scripted, and records what they were shown.
pub struct Scripted {
    pub answer: bool,
    pub shown: Vec<Vec<String>>,
}

impl Scripted {
    pub fn says(answer: bool) -> Self {
        Self {
            answer,
            shown: Vec::new(),
        }
    }
}

impl Confirm for Scripted {
    fn confirm(&mut self, review: &Review<'_>) -> Result<bool, ApproveError> {
        self.shown.push(review.changes.to_vec());
        Ok(self.answer)
    }
}
