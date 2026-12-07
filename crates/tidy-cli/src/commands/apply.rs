//! `tidy apply <file>`: plan, show, ask on the terminal, then write with the engine's runner.
//!
//! The runner does everything that keeps the phone safe: it takes the write lock, checks the
//! phone's identity, saves a backup, journals the intent, sends the one safe wire form, reads
//! the phone back over a settle window and judges the result. The CLI adds the person: it shows
//! tidy's own change lines and mints the [`Approval`] only after the person types the
//! confirmation.

use std::path::Path;
use std::time::{Duration, SystemTime};

use tidy_core::{Device, HelperList, ReadbackPolicy, WireFlags};
use tidy_engine::{ApplyRequest, Approval, Host, Report, apply, recover};

use super::plan::{self, Planned};
use super::{Ctx, REAL_PHONE_WRITE, Res, Target, apply_id, confirm, demo_config, page_ids};
use crate::env::CliError;
use crate::format::{clean, outcome};

pub(super) async fn run(ctx: &mut Ctx<'_>, file: &Path, glitch: bool) -> Res<()> {
    if !ctx.demo {
        return Err(CliError::failed(REAL_PHONE_WRITE));
    }
    let layout = plan::read_file(file)?;
    let Target::Demo(phone) = ctx.open().await? else {
        return Err(CliError::failed(REAL_PHONE_WRITE));
    };
    let disk = ctx.disk()?;
    let stores = disk.stores();
    let config = demo_config();
    let udid = phone.info().udid.clone();

    // Close what an earlier run left open before this write needs the phone.
    close_open_writes(ctx, &*phone, &stores, &config).await?;

    let planned = plan::make(&*phone, &layout).await?;
    plan::show(ctx.out, &planned)?;
    if planned.changes.is_empty() {
        return Ok(());
    }
    let n = planned.changes.iter().count();
    if !confirm(ctx, "apply", n, "write these changes to the phone")? {
        writeln!(ctx.out, "Cancelled. Nothing was written.")?;
        return Ok(());
    }

    if glitch {
        phone.glitch_after_next_send();
    }
    let Planned { mut loaded, .. } = planned;
    let approved = Approval::of(&udid, &loaded.session);
    let id = apply_id();
    writeln!(
        ctx.out,
        "Writing as {id}. tidy saves a backup, sends the layout and reads the phone back; this takes a few seconds."
    )?;
    let mut ids = page_ids();
    let now = SystemTime::now;
    let report = apply(
        &*phone,
        &stores,
        ApplyRequest {
            id,
            udid,
            session: &mut loaded.session,
            approved,
            flags: WireFlags::default(),
            policy: ReadbackPolicy::default(),
            helpers: HelperList::default(),
            config,
            reply_wait: Duration::from_secs(3),
        },
        Host {
            page_ids: &mut ids,
            now: &now,
            stop_after: None,
        },
    )
    .await
    .map_err(|_| CliError::failed("the write stopped early"))?;
    finish(ctx, &report)
}

/// Run the engine's recovery on `dev`: close writes a crash left open, and say what it found.
/// A busy lock or an unreadable store is reported, and the command goes on: the runner refuses
/// a write that still has an open one before it.
pub(super) async fn close_open_writes<D: Device>(
    ctx: &mut Ctx<'_>,
    dev: &D,
    stores: &tidy_engine::Stores<'_, crate::env::BackupDir>,
    config: &tidy_core::ApplyConfig,
) -> Res<()> {
    let udid = dev.info().udid.clone();
    match recover(dev, stores, &udid, config).await {
        Ok(found) => {
            for r in &found {
                if r.closed && r.offer.is_none() {
                    let (text, _) = outcome(&r.outcome);
                    writeln!(
                        ctx.out,
                        "Recovered write {}: {text}",
                        clean(&r.apply.to_string())
                    )?;
                }
            }
        }
        Err(e) => writeln!(ctx.out, "Recovery did not run: {e}.")?,
    }
    Ok(())
}

fn finish(ctx: &mut Ctx<'_>, report: &Report) -> Res<()> {
    let (text, ok) = outcome(&report.outcome);
    writeln!(ctx.out, "{text}")?;
    if let Some(id) = &report.backup {
        writeln!(ctx.out, "Backup: {id}")?;
    }
    for w in &report.warnings {
        writeln!(ctx.out, "Warning: {}", clean(&w.to_string()))?;
    }
    if let Some(e) = &report.store_error {
        writeln!(ctx.out, "Store: {e}")?;
    }
    if ok {
        Ok(())
    } else {
        Err(CliError::failed("the write did not end verified"))
    }
}
