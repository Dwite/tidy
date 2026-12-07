//! `tidy approve [<request>]`: the human side of an approval request.
//!
//! A model files a request through `tidy mcp`; this command, in another process, lists what
//! waits or decides one. The decision is `tidy-approve`'s: a fresh read of the phone, a new
//! plan, tidy's own change lines, a typed `apply <n>` on a terminal, and the engine's runner for
//! the write. The request file decides nothing.
//!
//! Like `tidy apply`, it writes only to the Demo phone in this version.

use std::io::Write;
use std::sync::Arc;

use tidy_approve::{ApproveError, Confirm, Decided, Review, SystemHost, decide, pending};
use tidy_engine::tools::{DEFAULT_TTL, RequestId, RequestView, WriteSettings};
use tidy_engine::{ApprovalQueue, HumanTools};

use super::apply::close_open_writes;
use super::{CANCELLED, Ctx, REAL_PHONE_APPROVE, Res, Target, demo_config};
use crate::env::{CliError, Terminal};
use crate::format::{self, clean, clean_message};

/// A person on the CLI's terminal, as [`Confirm`] for `tidy-approve`. It shows the review's
/// lines and asks for the phrase the review makes (`apply <n>`).
struct Person<'a> {
    out: &'a mut dyn Write,
    term: &'a mut dyn Terminal,
}

impl Confirm for Person<'_> {
    fn confirm(&mut self, review: &Review<'_>) -> Result<bool, ApproveError> {
        if !self.term.is_interactive() {
            return Err(ApproveError::NotATerminal);
        }
        let io = |e: std::io::Error| ApproveError::Io(e.kind());
        writeln!(self.out, "tidy will change the Home Screen:").map_err(io)?;
        for line in review.changes {
            writeln!(self.out, "  {}", clean_message(line)).map_err(io)?;
        }
        let phrase = review.phrase();
        let answer = self
            .term
            .ask(&format!(
                "Type `{phrase}` to write these changes to the phone; anything else denies: "
            ))
            .map_err(io)?;
        Ok(answer.trim() == phrase)
    }
}

pub(super) async fn run(ctx: &mut Ctx<'_>, request: Option<&str>) -> Res<()> {
    if !ctx.demo {
        return Err(CliError::failed(REAL_PHONE_APPROVE));
    }
    // A pipe cannot approve, and a refused run must not deny the request it was asked about:
    // `tidy-approve` treats a failed prompt as no.
    if request.is_some() && !ctx.term.is_interactive() {
        return Err(CliError::failed(
            "`tidy approve` needs a terminal: tidy asks you to confirm each write, and a pipe or \
             a script cannot. Nothing was sent.",
        ));
    }
    let Target::Demo(phone) = ctx.open().await? else {
        return Err(CliError::failed(REAL_PHONE_APPROVE));
    };
    let paths = ctx.paths();
    let disk = ctx.disk()?;
    let config = demo_config();
    if request.is_some() {
        // Close what an earlier run left open before this write needs the phone.
        close_open_writes(ctx, &*phone, &disk.stores(), &config).await?;
    }
    let queue = ApprovalQueue::open_in(&paths.base, DEFAULT_TTL)
        .map_err(|e| CliError::failed(format!("tidy cannot open the approval queue: {e}")))?;
    let crate::env::Disk { store, backups } = disk;
    let tools = HumanTools::new(
        phone,
        backups,
        Arc::new(store),
        queue,
        WriteSettings {
            config,
            reply_wait: std::time::Duration::from_secs(3),
            ..WriteSettings::default()
        },
    );
    let Some(request) = request else {
        return list(ctx, &tools);
    };

    let id = RequestId(request.to_owned());
    let mut host = SystemHost::new();
    let mut person = Person {
        out: &mut *ctx.out,
        term: &mut *ctx.term,
    };
    let decided = decide(&tools, &id, &mut person, host.host())
        .await
        .map_err(|e| CliError::failed(refusal(&e)))?;
    match decided {
        Decided::Denied => Err(CliError::failed(CANCELLED)),
        Decided::Applied(report) => {
            let (text, ok) = format::report(&report);
            writeln!(ctx.out, "{text}")?;
            if let Some(backup) = &report.backup {
                writeln!(ctx.out, "Backup: {backup}")?;
            }
            for w in &report.warnings {
                writeln!(ctx.out, "Warning: {}", clean(&w.to_string()))?;
            }
            if ok {
                Ok(())
            } else {
                Err(CliError::failed("the write did not end verified"))
            }
        }
    }
}

/// What the person is told when `tidy-approve` gives no decision.
fn refusal(e: &ApproveError) -> String {
    match e {
        ApproveError::Tool(t) => format!("{t}. Nothing was written."),
        ApproveError::Apply(a) => format!("the write did not run: {a}"),
        ApproveError::NotATerminal => {
            "`tidy approve` needs a terminal. Nothing was sent.".to_owned()
        }
        ApproveError::Io(kind) => format!("the terminal failed: {kind}. Nothing was written."),
    }
}

fn list<D, B, S>(ctx: &mut Ctx<'_>, tools: &HumanTools<D, B, S>) -> Res<()>
where
    D: tidy_engine::WriteDevice + 'static,
    B: tidy_core::Backups,
    S: tidy_engine::Locks + tidy_engine::Journals + tidy_engine::PinLedger + 'static,
{
    let waiting = pending(tools).map_err(|e| CliError::failed(e.to_string()))?;
    if waiting.is_empty() {
        writeln!(ctx.out, "No request waits for you.")?;
        return Ok(());
    }
    writeln!(ctx.out, "{} request(s) wait for you:", waiting.len())?;
    for r in &waiting {
        show(ctx, r)?;
    }
    writeln!(ctx.out, "Decide one with `tidy approve <request>`.")?;
    Ok(())
}

fn show(ctx: &mut Ctx<'_>, r: &RequestView) -> Res<()> {
    writeln!(
        ctx.out,
        "{}: {} change(s)",
        clean(&r.request.0),
        r.proposal.changes.len()
    )?;
    for line in &r.proposal.changes {
        writeln!(ctx.out, "  {}", clean_message(line))?;
    }
    Ok(())
}
