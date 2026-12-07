//! `tidy plan <file>`: show what a layout file would change. Reads the phone; writes nothing.
//! `tidy apply` runs the same plan first.

use std::io::Write;
use std::path::Path;

use tidy_core::{ChangeSet, Device, Names, Source, Udid, WireFlags, WriteContext, diff, validate};

use super::{Ctx, Loaded, Res, load, on_phone};
use crate::env::CliError;
use crate::format::{clean, clean_message};
use crate::layout_file::{LayoutFile, MAX_BYTES, plan};

/// A layout file read from `path`.
pub(super) fn read_file(path: &Path) -> Res<LayoutFile> {
    let len = std::fs::metadata(path)
        .map_err(|e| CliError::failed(format!("tidy cannot read the layout file: {e}")))?
        .len();
    if len > MAX_BYTES {
        return Err(CliError::failed(format!(
            "the layout file is {len} bytes; tidy reads at most {MAX_BYTES}"
        )));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| CliError::failed(format!("tidy cannot read the layout file: {e}")))?;
    LayoutFile::parse(&text).map_err(|e| CliError::failed(e.to_string()))
}

/// A plan: the phone's state, the draft the file makes of it, and what changes.
pub(super) struct Planned {
    pub loaded: Loaded,
    pub changes: ChangeSet,
    pub names: Names,
    pub warnings: Vec<String>,
}

/// Plan `file` on `dev`. Refuses a file for another phone, a file that does not fit the phone,
/// and a layout the engine would refuse to write.
pub(super) async fn make<D: Device>(dev: &D, file: &LayoutFile) -> Res<Planned> {
    if let Some(d) = &file.device {
        let same = Udid::parse(d).is_ok_and(|u| u.same_device(&dev.info().udid));
        if !same {
            return Err(CliError::failed(
                "the layout file is for another phone (its `device` is not this phone's id)",
            ));
        }
    }
    let mut loaded = load(dev).await?;
    if loaded.session.layout().read_only().is_some() {
        return Err(CliError::failed(
            "the Home Screen has a shape tidy does not write (view-only); `tidy read` still works",
        ));
    }
    plan(&mut loaded.session, file).map_err(|e| CliError::failed(e.to_string()))?;
    let (base, draft) = (loaded.session.base(), loaded.session.layout());
    let changes = diff(base, draft);
    let names = Names::for_layouts(base, draft);
    let mut warnings = Vec::new();
    match &loaded.inventory {
        Some(inventory) => {
            let cx = WriteContext {
                source: Source::of(&dev.info().udid, &loaded.session),
                inventory,
                grid: draft.grid(),
                flags: &WireFlags::default(),
            };
            match validate(draft, &cx) {
                Ok(v) => warnings.extend(v.warnings().iter().map(ToString::to_string)),
                Err(rejection) => {
                    return Err(CliError::failed(format!(
                        "tidy would refuse to write this layout. {}",
                        rejection.reveal()
                    )));
                }
            }
        }
        None => warnings.push(
            "tidy could not read the list of apps, so it cannot check the layout before the write."
                .to_owned(),
        ),
    }
    Ok(Planned {
        loaded,
        changes,
        names,
        warnings,
    })
}

/// Print a plan: tidy's own lines for each change, and the warnings.
pub(super) fn show(out: &mut dyn Write, p: &Planned) -> std::io::Result<()> {
    if p.changes.is_empty() {
        writeln!(out, "No changes: the phone already shows this layout.")?;
    } else {
        writeln!(out, "{} change(s):", p.changes.iter().count())?;
        writeln!(out, "{}", clean_message(&p.changes.describe(&p.names)))?;
    }
    for w in &p.warnings {
        writeln!(out, "Warning: {}", clean(w))?;
    }
    Ok(())
}

pub(super) async fn run(ctx: &mut Ctx<'_>, file: &Path) -> Res<()> {
    let file = read_file(file)?;
    let target = ctx.open().await?;
    let planned = on_phone!(&target, dev => make(&**dev, &file).await)?;
    show(ctx.out, &planned)?;
    if !planned.changes.is_empty() {
        writeln!(
            ctx.out,
            "Nothing was written. `tidy apply` asks before it writes."
        )?;
    }
    Ok(())
}
