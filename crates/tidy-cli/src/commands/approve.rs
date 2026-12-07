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
use tidy_engine::{ApplyError, ApprovalQueue, HumanTools};

use super::apply::{close_open_writes, finish};
use super::{CANCELLED, Ctx, REAL_PHONE_APPROVE, Res, Target, demo_config};
use crate::env::{CliError, Terminal};
use crate::format::{clean, clean_message};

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
    // The Demo phone takes up the steps other processes add to its log before each read, and
    // refuses a send over a log that changed since: a request decided after another process
    // wrote is stale, never written over that write.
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
    let decided = decide(&tools, &id, &mut person, host.host()).await;
    conclude(ctx, decided)
}

/// Tell the person how the decision ended. A write that ran is always shown in full, with its
/// backup and any Restore offer, through the same lines as `tidy apply`.
fn conclude(ctx: &mut Ctx<'_>, decided: Result<Decided, ApproveError>) -> Res<()> {
    match decided {
        Ok(Decided::Denied) => Err(CliError::failed(CANCELLED)),
        Ok(Decided::Applied(report)) => finish(ctx, &report),
        // The write ran: the report is what the phone went through, with its backup and any
        // Restore offer. Only the request does not say how it ended.
        Err(ApproveError::Apply(ApplyError::Unrecorded { report, error })) => {
            let shown = finish(ctx, &report);
            writeln!(
                ctx.out,
                "The request could not record this write ({}): it may still say `applying`.",
                clean_message(&error.to_string())
            )?;
            shown.and(Err(CliError::failed(
                "the write ran, but its request did not record it",
            )))
        }
        Err(e) => Err(CliError::failed(refusal(&e))),
    }
}

/// What the person is told when `tidy-approve` gives no decision.
fn refusal(e: &ApproveError) -> String {
    match e {
        ApproveError::Tool(t) | ApproveError::Apply(ApplyError::Tool(t)) => {
            format!("{t}. Nothing was written.")
        }
        ApproveError::Apply(ApplyError::Expired) => {
            "the approval expired. Nothing was written.".to_owned()
        }
        // Neither is reached from `run`: it asks for no stop, and it reports an unrecorded write
        // itself. Neither is a write that did not run.
        ApproveError::Apply(a @ (ApplyError::Stopped(_) | ApplyError::Unrecorded { .. })) => {
            format!(
                "the write did not reach its end here: {a}. The next tidy command reads the \
                 phone and says how it ended."
            )
        }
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

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use tidy_core::{Device, HelperList, ReadbackPolicy, WireFlags};
    use tidy_engine::tools::ToolError;
    use tidy_engine::{ApplyRequest, Approval, Host, Report, apply};

    use super::*;
    use crate::commands::{apply_id, page_ids, plan};
    use crate::env::{Disk, Paths};
    use crate::phone::SimPhone;

    struct NoTerminal;

    impl Terminal for NoTerminal {
        fn is_interactive(&self) -> bool {
            false
        }

        fn ask(&mut self, _: &str) -> std::io::Result<String> {
            Ok(String::new())
        }
    }

    /// A real write on an in-memory Demo phone that ends in a state tidy did not write: its
    /// report holds a backup and a Restore offer.
    fn a_write_that_left_a_restore_offer(root: &Path) -> Report {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("a runtime")
            .block_on(async {
                let disk = Disk::open(&Paths::of(root, true)).expect("the files");
                let phone = SimPhone::in_memory();
                let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/layout.toml");
                let layout = plan::read_file(&golden).expect("the golden file");
                let mut planned = plan::make(&phone, &layout).await.expect("a plan");
                let udid = phone.info().udid.clone();
                phone.glitch_after_next_send();
                let mut ids = page_ids();
                let now = SystemTime::now;
                apply(
                    &phone,
                    &disk.stores(),
                    ApplyRequest {
                        id: apply_id(),
                        approved: Approval::of(&udid, &planned.loaded.session),
                        udid,
                        session: &mut planned.loaded.session,
                        flags: WireFlags::default(),
                        policy: ReadbackPolicy::default(),
                        helpers: HelperList::default(),
                        config: demo_config(),
                        reply_wait: Duration::from_secs(3),
                    },
                    Host {
                        page_ids: &mut ids,
                        now: &now,
                        stop_after: None,
                    },
                )
                .await
                .expect("the write runs")
            })
    }

    /// A write that ran, but whose request did not take its end, is shown as `tidy apply` shows
    /// it: the outcome, the backup and the Restore offer. It is never "did not run".
    #[test]
    fn an_unrecorded_write_keeps_its_report_and_its_restore_offer() {
        let root = std::env::temp_dir().join(format!("tidy-cli-unrecorded-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let report = a_write_that_left_a_restore_offer(&root);
        assert!(report.backup.is_some(), "the write saved a backup");
        assert!(
            report.restore_offer().is_some(),
            "the write left a Restore offer"
        );

        let mut out = Vec::new();
        let mut term = NoTerminal;
        let mut ctx = Ctx {
            out: &mut out,
            term: &mut term,
            root: root.clone(),
            demo: true,
            udid: None,
        };
        let ended = conclude(
            &mut ctx,
            Err(ApproveError::Apply(ApplyError::Unrecorded {
                report: Box::new(report),
                error: ToolError::NoSuchRequest,
            })),
        );
        let _ = std::fs::remove_dir_all(&root);
        let err = ended.expect_err("the person learns the request did not record it");
        let out = String::from_utf8(out).expect("UTF-8");
        let all = format!("{out}\n{err}");
        assert!(out.contains("Backup: "), "{all}");
        assert!(out.contains("tidy restore"), "{all}");
        assert!(out.contains("could not record"), "{all}");
        assert!(!all.contains("did not run"), "{all}");
    }
}
