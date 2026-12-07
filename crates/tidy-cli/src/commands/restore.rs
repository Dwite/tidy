//! `tidy restore`: undo a write that ended in a state tidy did not write.
//!
//! The engine offers a Restore only then: the phone shows neither the old layout nor the new
//! one, and tidy sent nothing more (G10). Recovery reads the journals and gives every offer
//! that is still open. The person sees what the Restore would change, confirms on the terminal,
//! and the engine's runner sends the backup as an apply of its own, with a fresh check of the
//! phone.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tidy_core::{
    Backups, ChangeSet, Device, HelperList, Names, ReadbackPolicy, Udid, WireFlags, canon, diff,
};
use tidy_engine::{ApplyId, Host, Recovered, RestoreOffer, RestoreRequest, restore};

use super::apply::say_recovered;
use super::{
    CANCELLED, Ctx, REAL_PHONE_WRITE, Res, Target, apply_id, confirm, demo_config, load, page_ids,
};
use crate::env::{CliError, Disk};
use crate::format::{self, clean, clean_message};
use crate::phone::SimPhone;

pub(super) async fn run(ctx: &mut Ctx<'_>, which: Option<&str>) -> Res<()> {
    if !ctx.demo {
        return Err(CliError::failed(REAL_PHONE_WRITE));
    }
    let Target::Demo(phone) = ctx.open().await? else {
        return Err(CliError::failed(REAL_PHONE_WRITE));
    };
    let disk = ctx.disk()?;
    let config = demo_config();
    let udid = phone.info().udid.clone();

    // Recovery closes what a crash left open, and gives every Restore offer still open.
    let found = tidy_engine::recover(&*phone, &disk.stores(), &udid, &config)
        .await
        .map_err(|e| CliError::failed(format!("tidy could not check its journals: {e}")))?;
    let mut offers = open_offers(ctx, found)?;
    let Some((source, offer)) = choose(ctx, &mut offers, which)? else {
        return Ok(());
    };

    let n = show_changes(ctx, &phone, &disk, &udid, &source, &offer).await?;
    if !confirm(ctx, "restore", n, "restore the backup to the phone")? {
        return Err(CliError::failed(CANCELLED));
    }

    let id = apply_id();
    writeln!(ctx.out, "Restoring as {id}; this takes a few seconds.")?;
    let mut ids = page_ids();
    let now = SystemTime::now;
    let report = restore(
        &*phone,
        &disk.stores(),
        RestoreRequest {
            id,
            offer,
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
    .map_err(|_| CliError::failed("the Restore stopped early"))?;
    let (text, ok) = format::report(&report);
    writeln!(ctx.out, "{text}")?;
    if ok {
        Ok(())
    } else {
        Err(CliError::failed("the Restore did not end verified"))
    }
}

/// The offers recovery found. Writes it closed on the way are reported.
fn open_offers(ctx: &mut Ctx<'_>, found: Vec<Recovered>) -> Res<Vec<(ApplyId, RestoreOffer)>> {
    let mut offers = Vec::new();
    for r in found {
        say_recovered(ctx, &r)?;
        if let Some(o) = r.offer {
            offers.push((r.apply, o));
        }
    }
    Ok(offers)
}

/// The offer to restore: the one named, or the only one. `None` when there is none.
fn choose(
    ctx: &mut Ctx<'_>,
    offers: &mut Vec<(ApplyId, RestoreOffer)>,
    which: Option<&str>,
) -> Res<Option<(ApplyId, RestoreOffer)>> {
    let at = match (which, offers.len()) {
        (_, 0) => {
            writeln!(
                ctx.out,
                "No Restore offer is open. tidy offers a Restore only when a write ended in a \
                 state it did not write."
            )?;
            return Ok(None);
        }
        (Some(id), _) => offers
            .iter()
            .position(|(a, _)| a.as_str() == id)
            .ok_or_else(|| {
                CliError::failed(format!("no open Restore offer for the write {}", clean(id)))
            })?,
        (None, 1) => 0,
        (None, _) => {
            for (a, o) in offers.iter() {
                writeln!(ctx.out, "Restore offer: write {a}, backup {}", o.backup())?;
            }
            return Err(CliError::failed(
                "several Restore offers are open; name one: `tidy restore <apply-id>`",
            ));
        }
    };
    Ok(Some(offers.swap_remove(at)))
}

/// Print what the Restore would change: the phone as it is now, against the backup. Gives the
/// number of changes. Refuses, before any prompt, a phone that is not in the state the offer
/// showed (`offer.seen()`): the lines would not be the ones the offer stands for, and the engine
/// refuses that Restore anyway.
///
/// The backup is read as the same phone's state, so pages and folders keep their keys (G5).
/// Placement lines show only when the canonical forms differ, as in the app: the keys of folders
/// a write made differ between a backup and a read.
async fn show_changes(
    ctx: &mut Ctx<'_>,
    phone: &SimPhone,
    disk: &Disk,
    udid: &Udid,
    source: &ApplyId,
    offer: &RestoreOffer,
) -> Res<usize> {
    let mut now = load(phone).await?;
    writeln!(
        ctx.out,
        "Restore offer from write {source}: backup {}",
        offer.backup()
    )?;
    if now.session.observed() != offer.seen() {
        return Err(CliError::failed(
            "the phone changed since that write, so tidy refuses the Restore: it would undo \
             changes nobody saw. Nothing was sent. Run `tidy read` and look; a `tidy apply` that \
             ends verified closes the offer.",
        ));
    }
    let phone_now = now.session.layout().clone();
    let saved = Backups::load(&disk.backups, udid, offer.backup())
        .map_err(|e| CliError::failed(format!("tidy cannot load the backup: {e}")))?;
    now.session
        .reread(&saved, Arc::clone(phone_now.grid()))
        .map_err(|_| CliError::failed("tidy cannot understand the backup"))?;
    let backup = now.session.layout();
    let changes = if canon(&phone_now) == canon(backup) {
        ChangeSet::default()
    } else {
        diff(&phone_now, backup)
    };
    let n = changes.iter().count();
    if changes.is_empty() {
        writeln!(ctx.out, "The phone already shows the backup's layout.")?;
    } else {
        let names = Names::for_layouts(&phone_now, backup);
        writeln!(ctx.out, "{n} change(s) to go back to the backup:")?;
        writeln!(ctx.out, "{}", clean_message(&changes.describe(&names)))?;
    }
    Ok(n)
}
