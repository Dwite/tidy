//! `tidy demo` and `tidy demo reset`: the simulated phone itself.

use super::{Ctx, Res};
use crate::args::DemoAction;
use crate::env::CliError;
use crate::phone::{DEMO_NAME, SimPhone};

pub(super) fn run(ctx: &mut Ctx<'_>, action: &DemoAction) -> Res<()> {
    let paths = ctx.paths();
    match action {
        DemoAction::Reset => {
            match std::fs::remove_dir_all(&paths.base) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(CliError::failed(format!(
                        "tidy cannot remove the Demo phone's files: {e}"
                    )));
                }
            }
            writeln!(
                ctx.out,
                "The Demo phone is back to its seed. Its backups and journals are gone."
            )?;
        }
        DemoAction::Status => {
            let phone =
                SimPhone::open(&paths.phone).map_err(|e| CliError::failed(e.to_string()))?;
            let steps =
                SimPhone::history(&paths.phone).map_err(|e| CliError::failed(e.to_string()))?;
            writeln!(
                ctx.out,
                "{DEMO_NAME}: a simulated phone with a made-up Home Screen. Nothing here is real."
            )?;
            writeln!(
                ctx.out,
                "It has {} page(s) and has taken {steps} step(s) since its seed.",
                phone.page_ids().len()
            )?;
            writeln!(ctx.out, "Its files: {}", paths.base.display())?;
            writeln!(ctx.out)?;
            writeln!(ctx.out, "Try:")?;
            writeln!(ctx.out, "  tidy demo read --format toml > layout.toml")?;
            writeln!(ctx.out, "  (edit layout.toml)")?;
            writeln!(ctx.out, "  tidy demo plan layout.toml")?;
            writeln!(ctx.out, "  tidy demo apply layout.toml")?;
            writeln!(ctx.out, "  tidy demo backups")?;
            writeln!(
                ctx.out,
                "  tidy demo apply layout.toml --glitch   (then: tidy demo restore)"
            )?;
            writeln!(ctx.out, "  tidy demo reset")?;
        }
    }
    Ok(())
}
