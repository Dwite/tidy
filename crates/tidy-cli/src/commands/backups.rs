//! `tidy backups`: the backups tidy saved before its writes, from the journals.

use std::sync::Arc;

use tidy_core::Device;
use tidy_engine::tools::DEFAULT_TTL;
use tidy_engine::{ApprovalQueue, ModelTools};

use super::read::tool_error;
use super::{Ctx, Res, on_phone};
use crate::env::Disk;
use crate::format::clean;

pub(super) async fn run(ctx: &mut Ctx<'_>) -> Res<()> {
    let target = ctx.open().await?;
    let disk = ctx.disk()?;
    on_phone!(target, dev => list(ctx, dev, &disk))
}

fn list<D: Device + 'static>(ctx: &mut Ctx<'_>, dev: Arc<D>, disk: &Disk) -> Res<()> {
    let tools = ModelTools::new(
        dev,
        Arc::new(disk.store.clone()),
        ApprovalQueue::new(DEFAULT_TTL),
    );
    let found = tools.list_backups().map_err(|e| tool_error(&e))?;
    if found.backups.is_empty() {
        writeln!(ctx.out, "No backups yet. tidy saves one before each write.")?;
        return Ok(());
    }
    for b in &found.backups {
        let ended = match b.ended.as_deref() {
            None => "open (not closed yet)".to_owned(),
            Some("changed") => "changed (a Restore may be open: `tidy restore`)".to_owned(),
            Some(word) => word.to_owned(),
        };
        writeln!(
            ctx.out,
            "{}  {} {}  {}",
            clean(&b.backup),
            clean(&b.kind),
            clean(&b.apply),
            clean(&ended)
        )?;
    }
    Ok(())
}
