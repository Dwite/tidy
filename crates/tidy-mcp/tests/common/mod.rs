//! Shared test support: the Demo phone behind the read port (a model surface has no write half),
//! and an MCP client wired to the server over an in-process pipe.
#![allow(dead_code, clippy::unused_async_trait_impl)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::Value;
use tidy_core::{
    BundleId, Device, DeviceError, DeviceInfo, Looks, PngBytes, RawInventory, RawMessage,
    RawMetrics, RawReply, Transport, Udid,
};
use tidy_engine::{ApprovalQueue, MemStore, ModelTools};
use tidy_mcp::TidyMcp;
use tidy_sim::{LookupOptions, NoFaults, SimSession};

/// The Demo phone (`tidy_sim::fixture::demo_device`) behind the read port. It has no write half:
/// the sim's own log of `setIconState` commands says whether anything was sent.
pub struct DemoPhone {
    sim: Mutex<SimSession<NoFaults>>,
    info: DeviceInfo,
    looks: Looks,
    reads: AtomicU64,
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
            reads: AtomicU64::new(0),
        }
    }

    fn sim(&self) -> MutexGuard<'_, SimSession<NoFaults>> {
        self.sim.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `setIconState` commands that reached the phone (the sim's own log).
    pub fn sends(&self) -> usize {
        self.sim().sends()
    }

    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::SeqCst)
    }

    fn read<T>(
        &self,
        run: impl FnOnce(
            &mut SimSession<NoFaults>,
            tidy_sim::ConnId,
        ) -> Result<T, tidy_sim::SessionError>,
    ) -> Result<T, DeviceError> {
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
        self.reads.fetch_add(1, Ordering::SeqCst);
        let bytes = self.read(SimSession::get_icon_state)?;
        let r = RawReply::parse(Bytes::from(bytes))
            .map_err(|_| DeviceError::Protocol("not a plist"))?;
        self.looks.saw(&r);
        Ok(r)
    }

    async fn read_inventory(&self) -> Result<RawInventory, DeviceError> {
        let bytes = self.read(|s, c| s.lookup(c, &LookupOptions::for_write()))?;
        let m = RawMessage::parse(Bytes::from(bytes))
            .map_err(|_| DeviceError::Protocol("not a plist"))?;
        RawInventory::new(m.clone(), &m).map_err(DeviceError::Inventory)
    }

    async fn read_metrics(&self) -> Result<RawMetrics, DeviceError> {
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

/// An MCP client connected to a [`TidyMcp`] over `tools` through an in-process pipe.
pub async fn connect(tools: ModelTools<DemoPhone>) -> RunningService<RoleClient, ()> {
    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let _ = TidyMcp::new(tools).serve(server_io).await;
    });
    ().serve(client_io).await.expect("the client starts")
}

/// The model tools on `phone`, with the queue in `dir`.
pub fn tools_on(phone: &Arc<DemoPhone>, dir: &std::path::Path) -> ModelTools<DemoPhone> {
    ModelTools::new(
        Arc::clone(phone),
        Arc::new(MemStore::new()),
        ApprovalQueue::open(dir, std::time::Duration::from_secs(600)).expect("the queue opens"),
    )
}

/// Call a tool and give its structured result, panicking on a protocol error.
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
