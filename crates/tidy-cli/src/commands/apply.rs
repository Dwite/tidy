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
use tidy_engine::{ApplyRequest, Approval, Host, Recovered, Report, apply, recover};

use super::plan::{self, Planned};
use super::{
    CANCELLED, Ctx, REAL_PHONE_WRITE, Res, Target, apply_id, confirm, demo_config, page_ids,
};
use crate::env::CliError;
use crate::format::{self, clean, clean_message, outcome};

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
        return Err(CliError::failed(CANCELLED));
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

/// Run the engine's recovery on `dev`: close writes a crash left open, and say what it found,
/// before the plan: each write it closed, each write that stays open, each journal it could not
/// use, and each open Restore offer. A busy lock or an unreadable store is reported, and the
/// command goes on: the runner refuses a write that still has an open one before it.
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
                say_recovered(ctx, r)?;
                if let Some(o) = &r.offer {
                    writeln!(
                        ctx.out,
                        "A Restore offer is open for write {}, backup {}: `tidy restore` undoes \
                         that write. A write that ends verified closes the offer.",
                        clean(r.apply.as_str()),
                        clean(&o.backup().to_string())
                    )?;
                }
            }
        }
        Err(e) => writeln!(
            ctx.out,
            "Recovery did not run: {}.",
            clean_message(&e.to_string())
        )?,
    }
    Ok(())
}

/// Say what recovery did with one journal, but its Restore offer: a write it closed, a write that
/// stays open, and why the store could not use the journal.
pub(super) fn say_recovered(ctx: &mut Ctx<'_>, r: &Recovered) -> Res<()> {
    let id = clean(r.apply.as_str());
    let (text, _) = outcome(&r.outcome);
    if !r.closed {
        writeln!(
            ctx.out,
            "Write {id} is still open: {text} tidy refuses a new write until it closes; the next \
             command reads the phone again."
        )?;
    } else if r.offer.is_none() {
        writeln!(ctx.out, "Recovered write {id}: {text}")?;
    }
    if let Some(e) = &r.store_error {
        writeln!(
            ctx.out,
            "tidy could not use the journal of write {id}: {}.",
            clean_message(&e.to_string())
        )?;
    }
    Ok(())
}

/// Say how a write ended: the outcome, its backup, warnings and a store error. `Err` unless it
/// ended verified. `tidy apply` and `tidy approve` both end here.
pub(super) fn finish(ctx: &mut Ctx<'_>, report: &Report) -> Res<()> {
    let (text, ok) = format::report(report);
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
