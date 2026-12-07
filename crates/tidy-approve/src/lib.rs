//! `tidy approve`: the human side of an approval request (O§9, O§14 PR 13).
//!
//! A model process (the MCP server, or chat) files a request in the approval queue. This crate is
//! the other process: it lists the requests that wait, approves one on a fresh read of the phone,
//! shows tidy's own change lines from the plan it made itself, asks the human for a typed
//! confirmation, and runs the write. A request file never decides anything: the process that
//! runs [`decide`] reads the phone again, refuses any other content or grid (`stale`), plans the
//! ops again, refuses change lines other than the proposal's, and mints the approval in its own
//! memory ([`HumanTools::approve`]).
//!
//! This is a human-side crate: it turns `human-gate` on. The CLI calls it from `tidy approve`.
//! The pieces:
//!
//! - [`pending`]: the requests that wait for a human, oldest first.
//! - [`decide`]: approve one request, ask [`Confirm`], then apply it or deny it.
//! - [`TtyConfirm`]: the confirmation a person types on a terminal. It refuses a stdin that is
//!   not a terminal, and makes the person type a short phrase made from the plan
//!   (`apply 7`), so a pasted `y` cannot approve.
//! - [`SystemHost`]: the page ids and clock a write needs, from the system.

// These pedantic lints would force an attribute or a doc section on nearly every public item.
#![allow(clippy::must_use_candidate, clippy::missing_errors_doc)]

use std::fmt::Write as _;
use std::io::{BufRead, IsTerminal, Write};

use tidy_core::{Backups, PageUuid};
use tidy_engine::tools::{RequestId, RequestState, RequestView};
use tidy_engine::{
    ApplyError, ApprovalVia, Host, HumanTools, Journals, Locks, PinLedger, Report, ToolError,
    WriteDevice,
};

/// Why [`decide`] gave no decision.
#[derive(Debug, thiserror::Error)]
pub enum ApproveError {
    /// The request is not approvable: gone, expired, not pending, for another phone, or stale
    /// (the phone no longer holds what it was planned on). Nothing was written.
    #[error(transparent)]
    Tool(#[from] ToolError),
    /// The write did not run to a report. See [`ApplyError`].
    #[error(transparent)]
    Apply(#[from] ApplyError),
    /// Stdin is not a terminal: only a person at a terminal may approve.
    #[error("approving needs a terminal; run `tidy approve` in one")]
    NotATerminal,
    /// The terminal failed.
    #[error("the terminal failed: {0:?}")]
    Io(std::io::ErrorKind),
}

/// What [`decide`] did.
#[derive(Debug)]
pub enum Decided {
    /// The human confirmed and the write ran. The report says how it ended; the request is
    /// `done`.
    Applied(Box<Report>),
    /// The human did not confirm. The request is `denied` and nothing was written.
    Denied,
}

/// The requests that wait for a human, oldest first. A request that ended, or that a human
/// already approved, is not listed.
pub fn pending<D, B, S>(tools: &HumanTools<D, B, S>) -> Result<Vec<RequestView>, ToolError>
where
    D: WriteDevice + 'static,
    B: Backups,
    S: Locks + Journals + PinLedger + 'static,
{
    Ok(tools
        .try_requests()?
        .into_iter()
        .filter(|r| r.state == RequestState::Pending)
        .collect())
}

/// What a human sees before they confirm: tidy's own lines for what the write changes, from
/// the plan this process made on a fresh read. Names in double quotes are data.
#[derive(Debug)]
pub struct Review<'a> {
    pub request: &'a RequestId,
    pub changes: &'a [String],
}

impl Review<'_> {
    /// The phrase that confirms this review: `apply` and the number of changes. It comes from
    /// the plan, never from the model.
    pub fn phrase(&self) -> String {
        format!("apply {}", self.changes.len())
    }
}

/// Asks a human whether the write may run.
pub trait Confirm {
    /// `Ok(true)` only when a human said yes to exactly this review.
    fn confirm(&mut self, review: &Review<'_>) -> Result<bool, ApproveError>;
}

/// Approve request `id`, show the human the plan, and ask `confirm`. On yes the write runs to its
/// end; on no, or when `confirm` fails, the request is denied and nothing is sent.
///
/// An error from the approval itself (`Stale`, `Expired`, another phone) leaves the request as the
/// queue set it (`stale`, `expired`) or still `pending`.
pub async fn decide<D, B, S>(
    tools: &HumanTools<D, B, S>,
    id: &RequestId,
    confirm: &mut dyn Confirm,
    host: Host<'_>,
) -> Result<Decided, ApproveError>
where
    D: WriteDevice + 'static,
    B: Backups,
    S: Locks + Journals + PinLedger + 'static,
{
    let grant = tools.approve(id, ApprovalVia::CliTty).await?;
    let review = Review {
        request: grant.request(),
        changes: grant.changes(),
    };
    match confirm.confirm(&review) {
        Ok(true) => Ok(Decided::Applied(Box::new(tools.apply(grant, host).await?))),
        Ok(false) => {
            tools.deny(id)?;
            Ok(Decided::Denied)
        }
        Err(e) => {
            // The grant is dropped unused. A failed prompt is no, so the request is not left
            // approved.
            let _ = tools.deny(id);
            Err(e)
        }
    }
}

/// A person at a terminal. [`TtyConfirm::stdio`] is the one `tidy approve` uses.
pub struct TtyConfirm<R, W> {
    input: R,
    output: W,
    terminal: bool,
}

impl<R: BufRead, W: Write> TtyConfirm<R, W> {
    /// A prompt on `input` and `output`. `terminal` says whether `input` is a terminal; when it
    /// is not, [`Confirm::confirm`] refuses with [`ApproveError::NotATerminal`].
    pub fn new(input: R, output: W, terminal: bool) -> Self {
        Self {
            input,
            output,
            terminal,
        }
    }
}

impl TtyConfirm<std::io::BufReader<std::io::Stdin>, std::io::Stderr> {
    /// The process's stdin, with the prompt on stderr (stdout stays free for data). Refuses when
    /// stdin is not a terminal.
    pub fn stdio() -> Self {
        let stdin = std::io::stdin();
        let terminal = stdin.is_terminal();
        Self::new(std::io::BufReader::new(stdin), std::io::stderr(), terminal)
    }
}

/// `text` with every control character, and every character that reorders text, replaced, so a
/// name from the phone cannot move the cursor or hide a line on the terminal.
fn plain(text: &str) -> String {
    text.chars()
        .map(|c| {
            let hidden = c.is_control()
                || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
            if hidden { '\u{fffd}' } else { c }
        })
        .collect()
}

impl<R: BufRead, W: Write> Confirm for TtyConfirm<R, W> {
    fn confirm(&mut self, review: &Review<'_>) -> Result<bool, ApproveError> {
        if !self.terminal {
            return Err(ApproveError::NotATerminal);
        }
        let io = |e: std::io::Error| ApproveError::Io(e.kind());
        writeln!(self.output, "tidy will change the Home Screen:").map_err(io)?;
        for line in review.changes {
            writeln!(self.output, "  {}", plain(line)).map_err(io)?;
        }
        let phrase = review.phrase();
        write!(
            self.output,
            "Type `{phrase}` to write it, anything else to deny: "
        )
        .map_err(io)?;
        self.output.flush().map_err(io)?;
        let mut answer = String::new();
        self.input.read_line(&mut answer).map_err(io)?;
        Ok(answer.trim() == phrase)
    }
}

/// The page ids and the clock a write needs: random UUIDs, and the system time.
pub struct SystemHost {
    ids: Box<dyn FnMut() -> PageUuid + Send>,
}

impl Default for SystemHost {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemHost {
    pub fn new() -> Self {
        Self {
            ids: Box::new(random_page_uuid),
        }
    }

    /// The host for one write.
    pub fn host(&mut self) -> Host<'_> {
        Host {
            page_ids: &mut *self.ids,
            now: &std::time::SystemTime::now,
            stop_after: None,
        }
    }
}

/// A random version 4 UUID, uppercase, as iOS names a page.
fn random_page_uuid() -> PageUuid {
    let mut b = [0u8; 16];
    // A failed random source gives a fixed id: the runner refuses a payload whose page ids
    // repeat, so a broken source stops the write instead of writing a bad one.
    let _ = getrandom::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex = b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02X}");
        s
    });
    let text = format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    );
    PageUuid::parse(&text).unwrap_or_else(|_| {
        PageUuid::parse("00000000-0000-4000-8000-000000000000").expect("a fixed UUID parses")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_uuids_are_valid_and_differ() {
        let a = random_page_uuid();
        let b = random_page_uuid();
        assert_ne!(a, b);
        assert_eq!(a.as_str().len(), PageUuid::LEN);
    }

    #[test]
    fn plain_hides_controls() {
        assert_eq!(plain("a\u{1b}[2Jb\u{202e}c"), "a\u{fffd}[2Jb\u{fffd}c");
    }

    fn review<'a>(id: &'a RequestId, changes: &'a [String]) -> Review<'a> {
        Review {
            request: id,
            changes,
        }
    }

    #[test]
    fn only_the_phrase_confirms() {
        let id = RequestId("r-0000000000000001".to_owned());
        let changes = vec!["Move \"A\"".to_owned(), "Move \"B\"".to_owned()];
        for (typed, yes) in [
            ("apply 2\n", true),
            ("  apply 2  \n", true),
            ("y\n", false),
            ("yes\n", false),
            ("apply 1\n", false),
            ("apply\n", false),
            ("\n", false),
            ("", false),
        ] {
            let mut out = Vec::new();
            let mut tty = TtyConfirm::new(typed.as_bytes(), &mut out, true);
            assert_eq!(
                tty.confirm(&review(&id, &changes)).unwrap(),
                yes,
                "{typed:?}"
            );
            let shown = String::from_utf8(out).unwrap();
            assert!(shown.contains("apply 2"), "the prompt names the phrase");
            assert!(shown.contains("Move \"A\""), "the prompt shows the lines");
        }
    }

    #[test]
    fn a_pipe_does_not_approve() {
        let id = RequestId("r-0000000000000001".to_owned());
        let changes = vec!["Move \"A\"".to_owned()];
        let mut out = Vec::new();
        let mut tty = TtyConfirm::new("apply 1\n".as_bytes(), &mut out, false);
        assert!(matches!(
            tty.confirm(&review(&id, &changes)),
            Err(ApproveError::NotATerminal)
        ));
        assert!(out.is_empty(), "nothing is shown to a pipe");
    }
}
