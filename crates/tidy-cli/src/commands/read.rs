//! `tidy read`: print the Home Screen. Reads the phone; changes nothing.

use std::sync::Arc;

use tidy_core::{Device, HelperList, decode_inventory};
use tidy_engine::tools::DEFAULT_TTL;
use tidy_engine::{ApprovalQueue, MemStore, ModelTools, ToolError};

use super::{Ctx, Res, names, on_phone};
use crate::args::Format;
use crate::env::CliError;
use crate::format::layout_text;
use crate::layout_file::export;

/// A tool's error as a message: the kind, and what the phone or the decoder said.
pub(super) fn tool_error(e: &ToolError) -> CliError {
    match e {
        ToolError::Device { reason }
        | ToolError::Decode { reason }
        | ToolError::Store { reason } => CliError::failed(format!("{e}: {reason}")),
        other => CliError::failed(other.to_string()),
    }
}

pub(super) async fn run(ctx: &mut Ctx<'_>, format: Format) -> Res<()> {
    let target = ctx.open().await?;
    on_phone!(target, dev => show(ctx, dev, format).await)
}

async fn show<D: Device + 'static>(ctx: &mut Ctx<'_>, dev: Arc<D>, format: Format) -> Res<()> {
    // The tools layer, as MCP and chat use it: the view is the one they get. No file is touched.
    let tools = ModelTools::new(
        Arc::clone(&dev),
        Arc::new(MemStore::new()),
        ApprovalQueue::new(DEFAULT_TTL),
    );
    let view = tools.read_layout().await.map_err(|e| tool_error(&e))?;
    match format {
        Format::Json => {
            let text = serde_json::to_string_pretty(&view)
                .map_err(|e| CliError::failed(format!("tidy could not write JSON: {e}")))?;
            writeln!(ctx.out, "{text}")?;
        }
        Format::Toml => write!(ctx.out, "{}", export(&view))?,
        Format::Text => {
            let inventory = match dev.read_inventory().await {
                Ok(raw) => decode_inventory(&raw, &HelperList::default()).ok(),
                Err(_) => None,
            };
            write!(
                ctx.out,
                "{}",
                layout_text(&view, &names(inventory.as_ref()))
            )?;
        }
    }
    Ok(())
}
