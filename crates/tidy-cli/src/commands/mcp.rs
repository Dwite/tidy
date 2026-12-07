//! `tidy mcp`: the model-side tools over MCP on stdin and stdout.
//!
//! This is the one command a model drives, so it is kept apart from the ones that write. Three
//! things keep it model-side inside a binary that also writes:
//!
//! - It builds [`ModelTools`] and hands the server nothing else. No [`HumanTools`], no
//!   [`Approval`](tidy_engine::Approval), no write port is in reach of the code below.
//! - The phone it gives `ModelTools` is a [`ReadOnly`] view: a type that is a
//!   [`Device`](tidy_core::Device) and not a [`WriteDevice`](tidy_engine::WriteDevice), even
//!   when the phone behind it can write (the Demo phone can). The test
//!   `the_phone_the_mcp_server_holds_cannot_write` checks that at compile time.
//! - A request a model files waits in the queue until a person decides it in another process,
//!   `tidy approve`.
//!
//! `tidy-engine`'s `human-gate` feature is on in this binary (the CLI writes), and cargo unifies
//! features, so inside this binary the compiler alone does not stop `tidy-mcp` from reaching a
//! gated item. `scripts/model-side-guard.sh` proves that `tidy-mcp` builds without the feature
//! on its own; this file keeps the CLI's side of the seam narrow, so nothing wider is passed in.
//! A model process is still the same executable as `tidy approve`, run with a different
//! command: if that is too weak a boundary, split `tidy mcp` into its own binary.
//!
//! It serves the Demo phone only in this version. A real phone is refused before anything opens:
//! an MCP server for a real phone waits for tidy's first real-phone write and read-back.
//!
//! Stdout belongs to the MCP stream: the server writes nothing else to it. Errors go to stderr.

use std::sync::Arc;

use tidy_core::{
    BundleId, Device, DeviceError, DeviceInfo, Looks, PngBytes, RawInventory, RawMetrics, RawReply,
    Udid,
};
use tidy_engine::tools::DEFAULT_TTL;
use tidy_engine::{ApprovalQueue, JournalReader, ModelTools};
use tidy_mcp::TidyMcp;

use super::{Ctx, REAL_PHONE_MCP, Res};
use crate::env::CliError;
use crate::phone::SimPhone;

/// A phone seen through its read half only. It forwards every [`Device`] call and has no
/// [`WriteDevice`](tidy_engine::WriteDevice) impl, so what holds a `ReadOnly` cannot send.
pub(super) struct ReadOnly<D>(Arc<D>);

impl<D: Device> Device for ReadOnly<D> {
    fn info(&self) -> &DeviceInfo {
        self.0.info()
    }

    fn looks(&self) -> &Looks {
        self.0.looks()
    }

    async fn identify(&self) -> Result<Udid, DeviceError> {
        self.0.identify().await
    }

    async fn read_icon_state(&self) -> Result<RawReply, DeviceError> {
        self.0.read_icon_state().await
    }

    async fn read_inventory(&self) -> Result<RawInventory, DeviceError> {
        self.0.read_inventory().await
    }

    async fn read_metrics(&self) -> Result<RawMetrics, DeviceError> {
        self.0.read_metrics().await
    }

    async fn icon_png(&self, id: &BundleId) -> Result<Option<PngBytes>, DeviceError> {
        self.0.icon_png(id).await
    }

    async fn wallpaper_png(&self) -> Result<Option<PngBytes>, DeviceError> {
        self.0.wallpaper_png().await
    }
}

/// The model-side tools over `dev`, filing requests in the queue under `state_root`. This is
/// the whole of what the server gets: the phone's read half and the queue.
pub(super) fn tools<D: Device>(
    dev: Arc<D>,
    journals: Arc<dyn JournalReader>,
    queue: ApprovalQueue,
) -> ModelTools<ReadOnly<D>> {
    ModelTools::new(Arc::new(ReadOnly(dev)), journals, queue)
}

pub(super) async fn run(ctx: &mut Ctx<'_>) -> Res<()> {
    // Refused before any phone, file or stream is opened.
    if !ctx.demo {
        return Err(CliError::failed(REAL_PHONE_MCP));
    }
    let paths = ctx.paths();
    // The server lives across `tidy approve` runs: its Demo phone takes up their writes before
    // each read.
    let phone =
        Arc::new(SimPhone::open(&paths.phone).map_err(|e| CliError::failed(e.to_string()))?);
    let disk = ctx.disk()?;
    let queue = ApprovalQueue::open_in(&paths.base, DEFAULT_TTL)
        .map_err(|e| CliError::failed(format!("tidy cannot open the approval queue: {e}")))?;
    let journals: Arc<dyn JournalReader> = Arc::new(disk.store);
    TidyMcp::new(tools(phone, journals, queue))
        .serve_stdio()
        .await
        .map_err(|e| CliError::failed(e.to_string()))
}

#[cfg(test)]
mod tests {
    use std::marker::PhantomData;

    use tidy_engine::WriteDevice;

    use super::*;

    /// `WRITES` is `true` for a type that implements [`WriteDevice`]: an inherent constant wins
    /// over the trait's, and it exists only when the bound holds.
    struct Probe<T>(PhantomData<T>);

    trait Fallback {
        const WRITES: bool = false;
    }

    impl<T> Fallback for Probe<T> {}

    impl<T: WriteDevice> Probe<T> {
        const WRITES: bool = true;
    }

    #[test]
    fn the_phone_the_mcp_server_holds_cannot_write() {
        // The Demo phone itself can: the probe sees it. The view the server gets cannot, over
        // the same phone.
        assert_eq!(
            [
                Probe::<SimPhone>::WRITES,
                Probe::<ReadOnly<SimPhone>>::WRITES
            ],
            [true, false]
        );
    }
}
