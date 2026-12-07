//! The `tidy` command line (O§1, plan PR 9): a thin shell over the engine.
//!
//! ```text
//! tidy read [--format text|json|toml]   print the Home Screen
//! tidy plan <layout.toml>               show what the file would change; writes nothing
//! tidy apply <layout.toml>              show the changes, ask on the terminal, then write
//! tidy backups                          the backups tidy saved before each write
//! tidy restore [<apply-id>]             undo a write that ended in a state tidy did not write
//! tidy mcp                              serve the model-side tools over MCP on stdin and stdout
//! tidy approve [<request>]              list what a model asked for, or decide one on the terminal
//! tidy demo [reset | <command>]         the simulated Demo phone
//! ```
//!
//! # Phones
//!
//! `--demo` (or the `demo` subcommand) runs every command on the simulated phone of
//! `tidy-sim`: made-up apps, no USB, no real data. The Demo phone is kept between commands in
//! `<root>/demo`: its seed plus the writes sent to it. `tidy demo reset` forgets them.
//!
//! Without `--demo` the CLI reads the one phone on USB (`--udid` picks one of several). It
//! **writes to no real phone** in this version: `apply` and `restore` refuse before they open
//! a phone, because `tidy-device` has no write path until plan PR 10. `read`, `plan` and
//! `backups` work on a real phone and change nothing on it.
//!
//! # Safety
//!
//! The CLI keeps none of the safety logic. A write is the engine's runner: write lock, identity
//! check, backup before the send, journal, the one safe wire form, readback over a settle
//! window, judgement. The CLI adds the person. `apply` shows tidy's own change lines (written
//! by tidy from the plan, never by the layout file) and asks on a terminal: the person types
//! `apply <n>`, where `n` is the number of changes shown. When stdin or stdout is not a
//! terminal, `apply` refuses: a pipe or a script cannot approve a write. Only then does the CLI
//! mint the engine's `Approval`. The crate turns on `tidy-engine`'s `human-gate` feature for
//! that, as the app does; `scripts/model-side-guard.sh` lists it as a human crate.
//!
//! # A model asks, a person decides (`tidy mcp`, `tidy approve`)
//!
//! `tidy mcp` is the MCP server a model client runs (stdio, `tidy-mcp`): the model reads the
//! Home Screen, plans changes and files a request. It is model-side. It gets `ModelTools` over a
//! read-only view of the phone and the approval queue, and nothing else: no write port, no
//! approval (`commands/mcp.rs`; a test checks that its phone type cannot write, and
//! `scripts/model-side-guard.sh` checks that `tidy-mcp` builds without `human-gate`). The server
//! owns stdin and stdout for MCP; it prints nothing else there. It serves the Demo phone only:
//! without `--demo` it refuses before it opens a phone.
//!
//! `tidy approve` is the person's side, in another process. Without a request id it lists what
//! waits, with tidy's own change lines. With one it reads the phone again, plans again, shows
//! the change lines, and asks on the terminal for `apply <n>`; only then does the engine write.
//! Like `apply`, it needs a terminal, refuses a real phone for now, and exits 1 when the person
//! says no.
//!
//! Both open one queue: `<root>/requests` (`<root>/demo/requests` for the Demo phone), where
//! `<root>` is `--root`, else `$TIDY_HOME`, else the user data folder
//! (`~/Library/Application Support/tidy` on macOS, `~/.local/share/tidy` elsewhere). Give both
//! commands the same root. A request waits 10 minutes for a person.
//!
//! `restore` follows the engine's rule: a Restore is offered only after a write that left the
//! phone in neither the old state nor the new one. Recovery reads the journals and gives the
//! open offers; the person sees what the Restore would change and confirms with
//! `restore <n>`. `tidy apply --demo --glitch` makes the Demo phone change by itself right after
//! a write, so the write ends that way and there is something to restore.
//!
//! # The layout file
//!
//! A layout file is TOML, version 1. `tidy read --format toml` prints the phone's layout in this
//! form, as a file to start from; planning that file on the same phone changes nothing.
//!
//! ```toml
//! version = 1                    # required
//! device = "00000000-0000000000000000"   # optional: refuse the file on another phone
//! unlisted = "error"             # error | library | keep-end (below)
//!
//! dock = ["app.tidy.demo.mail", "app.tidy.demo.music"]   # optional
//!
//! [[page]]                       # one table per page, in order
//! items = [
//!   "app.tidy.demo.maps",
//!   { folder = "Work", pages = [["app.tidy.demo.tasks", "app.tidy.demo.notes"]] },
//!   { widget = "6F1C0000-0000-4000-8000-000000000001" },
//! ]
//! pins = { "app.tidy.demo.maps" = 5 }    # optional: item id = cell, from 0, row by row
//! ```
//!
//! - An item is named by the id `tidy read` prints: the bundle id of an app, the id of a web
//!   clip or a widget, `anon:<hex>` for an item without one. `{ widget = "<id>" }` is the same
//!   as the bare id; it marks the entry for the reader.
//! - A folder is `{ folder = "<name>", pages = [[...], [...]] }`: its items, page by page. A
//!   folder of that name that is on the phone is edited (the one that shares most items, when
//!   several share the name); otherwise a new folder is made, from at least two items. Folders
//!   are matched by name, so a rename is a new folder.
//! - `dock` lists the dock. Without the key the dock stays as it is. `[[page]]` lists the
//!   pages in order; a page of the file is the page at that position, and a position past the
//!   last page is a new page.
//! - `pins` lists the pins of one page. When the key is there, the page has exactly those pins;
//!   without it, the page's pins stay (a moved item loses its pin).
//! - `unlisted` says what happens to an item that is on the phone and not in the file.
//!   `error` (the default) refuses the file and names them. `library` takes unlisted apps off
//!   the Home Screen; they stay in the App Library. `keep-end` leaves them where they are,
//!   after the listed items of their page. Web clips, widgets and other items that are not
//!   apps must be listed in every mode: tidy cannot put them back (P10).
//! - An app that is in the App Library only cannot be put on the Home Screen from a file yet.
//!
//! The golden example is `tests/golden/layout.toml`, which a test plans on the Demo phone.
//!
//! # Structure
//!
//! [`args`] parses the command line into a [`args::Command`]; a subcommand is one more variant.
//! [`run`] runs it on an [`Env`], so a test drives the CLI with
//! its own streams, terminal and clock.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions,
    // Trait impls of `async fn` that have nothing to await (the in-memory Demo phone).
    clippy::unused_async_trait_impl
)]

pub mod args;
mod commands;
pub mod env;
pub mod format;
pub mod layout_file;
pub mod phone;
mod seed;

use std::io::Write;

use args::{Cli, Parsed, USAGE};
pub use env::{CliError, Env, Pace, StdTerminal, Terminal};

/// Run the CLI on `args` (the arguments after the program name). Returns the exit code: 0 on
/// success, 1 when the command ran and the answer is no, 2 for a command line that does not
/// parse.
pub fn run<I, S>(args: I, env: Env<'_>) -> u8
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let Env {
        out,
        err,
        terminal,
        pace,
        default_root,
    } = env;
    let result = match args::parse(args) {
        Ok(Parsed::Help) => write!(out, "{USAGE}").map_err(CliError::from),
        Ok(Parsed::Version) => {
            writeln!(out, "tidy {}", env!("CARGO_PKG_VERSION")).map_err(CliError::from)
        }
        Ok(Parsed::Run(cli)) => execute(*cli, out, terminal, pace, default_root),
        Err(e) => Err(CliError::Usage(e.to_string())),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "error: {}", format::clean_message(&e.to_string()));
            if matches!(e, CliError::Usage(_)) {
                let _ = writeln!(err, "try `tidy --help`");
            }
            e.code()
        }
    }
}

fn execute(
    cli: Cli,
    out: &mut dyn Write,
    terminal: &mut dyn Terminal,
    pace: Pace,
    default_root: Option<std::path::PathBuf>,
) -> Result<(), CliError> {
    let root = cli.root.or(default_root).ok_or_else(|| {
        CliError::Usage(
            "tidy does not know where to keep its files: pass --root <dir> or set TIDY_HOME"
                .to_owned(),
        )
    })?;
    let rt = pace
        .runtime()
        .map_err(|e| CliError::failed(format!("tidy cannot start its runtime: {e}")))?;
    let mut ctx = commands::Ctx {
        out,
        term: terminal,
        root,
        demo: cli.demo,
        udid: cli.udid,
    };
    rt.block_on(commands::run(&mut ctx, &cli.command))
}
