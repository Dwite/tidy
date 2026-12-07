//! What the chat panel shows, as plain data: the sign-in, the conversation and the input.
//!
//! No Rune and no threads here. [`ChatPanel::apply`] folds what the chat thread reports
//! ([`LinkEvent`]) into the state the view draws, so the same events always give the same panel.
//!
//! Text from the model reaches the screen as the model's own words, in its own message (G17). Every
//! other line here is tidy's: a tool row names the tool by tidy's words for it (or "an unknown
//! tool" for a name tidy does not have), a refusal shows the fixed words of [`ToolError`]'s
//! `Display`, and a change request shows the lines tidy wrote from its plan.

use std::collections::VecDeque;

use rune::TextEdit;
use tidy_chat::{AuthError, ChatError, ChatEvent, SignedIn, ToolResult};
use tidy_engine::tools::RequestId;
use tidy_engine::{ModelTools, ToolEffect};

use super::link::LinkEvent;
use crate::demo::DemoPhone;

/// Where the ChatGPT sign-in stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Account {
    /// The thread has not said yet.
    Checking,
    SignedOut,
    /// The browser is open on the sign-in page; tidy waits for it.
    SigningIn,
    SignedIn(SignedIn),
    /// The sign-in ended in an error. The kind only: no token, code or URL.
    Failed(AuthError),
    /// The chat could not start (no HTTP client).
    Unavailable,
}

/// How a tool call stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Done,
    /// tidy refused it: the fixed words of the error, not the arguments.
    Refused(String),
    TimedOut,
}

/// One tool call of the model: what it asked, and what came of it.
#[derive(Clone, PartialEq, Eq)]
pub struct ToolRow {
    pub call_id: String,
    /// The tool's name when it is one of tidy's, `None` for a name a model made up.
    pub tool: Option<&'static str>,
    pub effect: Option<ToolEffect>,
    pub status: ToolStatus,
    /// For `request_apply`: the request tidy filed. The sheet decides it.
    pub request: Option<RequestId>,
    /// For `request_apply`: tidy's own lines for what the request would change.
    pub changes: Vec<String>,
}

impl ToolRow {
    /// What the model asked, in tidy's words.
    #[must_use]
    pub fn asked(&self) -> &'static str {
        match self.tool {
            Some("read_layout") => "Read the Home Screen",
            Some("propose") => "Plan changes",
            Some("describe_proposal") => "Look at a plan again",
            Some("request_apply") => "Ask you to approve a change",
            Some("request_status") => "Check on a request",
            Some("list_backups") => "List the backups",
            Some("annotations") => "Read your marks",
            _ => "Call an unknown tool",
        }
    }

    /// What came of it, in words.
    #[must_use]
    pub fn result(&self) -> String {
        match &self.status {
            ToolStatus::Running => "Running".to_owned(),
            ToolStatus::Done if self.request.is_some() => "Request filed".to_owned(),
            ToolStatus::Done => "Done".to_owned(),
            ToolStatus::Refused(why) => format!("Refused: {why}"),
            ToolStatus::TimedOut => "Timed out".to_owned(),
        }
    }
}

/// A line of the conversation that is not a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The turn ended in this error.
    Turn(ChatError),
}

impl Notice {
    /// tidy's words for the error. Never the service's.
    #[must_use]
    pub fn text(self) -> &'static str {
        let Self::Turn(e) = self;
        match e {
            ChatError::SignInRequired | ChatError::Unauthorized => "Sign in with ChatGPT to go on.",
            ChatError::QuotaExhausted => "The ChatGPT usage limit is used up. Try again later.",
            ChatError::ModelNotFound => {
                "ChatGPT has no model by the name tidy asked for. Set TIDY_MODEL to a model your plan includes, then open tidy again."
            }
            ChatError::Overloaded(_) => "ChatGPT is busy right now. Try again in a moment.",
            ChatError::Network | ChatError::Timeout => "tidy could not reach ChatGPT.",
            ChatError::Cancelled => "Stopped.",
            ChatError::RoundLimit | ChatError::ToolLimit => {
                "The assistant took too many steps and was stopped."
            }
            _ => "The answer failed. Try again.",
        }
    }
}

/// One thing in the conversation, oldest first.
#[derive(Clone, PartialEq, Eq)]
pub enum Message {
    User(String),
    /// The model's words, growing while it streams.
    Assistant(String),
    Tool(ToolRow),
    Notice(Notice),
}

/// Words for the failed sign-in. Fixed: the service's own text never shows.
#[must_use]
pub fn sign_in_failure(e: AuthError) -> &'static str {
    match e {
        AuthError::Denied => "The sign-in was denied in the browser.",
        AuthError::TimedOut => "The browser did not finish the sign-in in time.",
        AuthError::NoPort => {
            "No local port was free for the sign-in. Quit other sign-ins and try again."
        }
        AuthError::Network | AuthError::Server(_) => "tidy could not reach the sign-in server.",
        _ => "The sign-in did not finish. Try again.",
    }
}

/// The panel's state.
pub struct ChatPanel {
    account: Account,
    messages: Vec<Message>,
    input: TextEdit,
    busy: bool,
    /// The sign-in page, while the browser is wanted there.
    sign_in_url: Option<String>,
    /// The model's text is still arriving into the last assistant message.
    streaming: bool,
    /// Requests the chat filed, oldest first.
    requests: Vec<RequestId>,
    /// Requests the person has not opened on the sheet yet, oldest first. A request opens only
    /// when the person clicks Review…: never by itself.
    unshown: VecDeque<RequestId>,
}

impl Default for ChatPanel {
    fn default() -> Self {
        Self::new()
    }
}

/// The tool a name stands for, from tidy's own table: the table's `'static` name, so no model text
/// is kept.
fn known(name: &str) -> Option<&'static str> {
    ModelTools::<DemoPhone>::specs()
        .iter()
        .map(|s| s.name)
        .find(|n| *n == name)
}

impl ChatPanel {
    #[must_use]
    pub fn new() -> Self {
        Self {
            account: Account::Checking,
            messages: Vec::new(),
            input: TextEdit::new(""),
            busy: false,
            sign_in_url: None,
            streaming: false,
            requests: Vec::new(),
            unshown: VecDeque::new(),
        }
    }

    #[must_use]
    pub fn account(&self) -> Account {
        self.account
    }

    #[must_use]
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    #[must_use]
    pub fn input(&self) -> &TextEdit {
        &self.input
    }

    pub fn input_mut(&mut self) -> &mut TextEdit {
        &mut self.input
    }

    /// A turn runs: the input waits, and Stop shows.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.busy
    }

    /// The sign-in page the browser was sent to, while tidy waits for it.
    #[must_use]
    pub fn sign_in_url(&self) -> Option<&str> {
        self.sign_in_url.as_deref()
    }

    /// The requests the chat filed, oldest first.
    #[must_use]
    pub fn requests(&self) -> &[RequestId] {
        &self.requests
    }

    /// Whether the person can send what the input holds.
    #[must_use]
    pub fn can_send(&self) -> bool {
        matches!(self.account, Account::SignedIn(_))
            && !self.busy
            && !self.input.text.trim().is_empty()
    }

    /// The requests the person has not opened yet, oldest first.
    pub fn unshown(&self) -> impl Iterator<Item = &RequestId> {
        self.unshown.iter()
    }

    /// The sheet showed request `id`: it is no longer waiting to be opened.
    pub fn opened(&mut self, id: &RequestId) {
        self.unshown.retain(|u| u != id);
    }

    /// The sign-in began: the browser is wanted.
    pub fn signing_in(&mut self) {
        self.account = Account::SigningIn;
        self.sign_in_url = None;
    }

    /// The person gave up on the sign-in.
    pub fn sign_in_cancelled(&mut self) {
        self.account = Account::SignedOut;
        self.sign_in_url = None;
    }

    /// Take what the input holds as the person's message. `None` while a turn runs, nobody is
    /// signed in or the input is empty.
    pub fn submit(&mut self) -> Option<String> {
        if !self.can_send() {
            return None;
        }
        let text = self.input.text.trim().to_owned();
        self.input.clear();
        self.messages.push(Message::User(text.clone()));
        self.busy = true;
        self.streaming = false;
        Some(text)
    }

    /// Forget the conversation (the chat thread forgets its own).
    pub fn clear(&mut self) {
        // The running turn stops with the conversation, and its last report is dropped
        // ([`super::ChatLink::reset`]): nothing else would end `busy`.
        self.busy = false;
        self.messages.clear();
        self.requests.clear();
        self.unshown.clear();
        self.streaming = false;
    }

    /// Fold one report of the chat thread into the panel. `true` when the view must run.
    pub fn apply(&mut self, event: LinkEvent) -> bool {
        match event {
            LinkEvent::Status(kind) => {
                self.sign_in_url = None;
                self.account = if kind == SignedIn::No {
                    Account::SignedOut
                } else {
                    Account::SignedIn(kind)
                };
            }
            LinkEvent::SignInUrl(url) => self.sign_in_url = Some(url),
            LinkEvent::SignInFailed(e) => {
                self.sign_in_url = None;
                self.account = Account::Failed(e);
            }
            LinkEvent::Unavailable => self.account = Account::Unavailable,
            LinkEvent::Chat(ev) => self.chat_event(ev),
        }
        true
    }

    fn chat_event(&mut self, ev: ChatEvent) {
        match ev {
            ChatEvent::TextDelta(delta) => {
                if self.streaming
                    && let Some(Message::Assistant(text)) = self.messages.last_mut()
                {
                    text.push_str(&delta);
                } else {
                    self.messages.push(Message::Assistant(delta));
                    self.streaming = true;
                }
            }
            ChatEvent::ToolCallStarted {
                call_id,
                name,
                effect,
            } => {
                self.streaming = false;
                self.messages.push(Message::Tool(ToolRow {
                    call_id,
                    tool: known(&name),
                    effect,
                    status: ToolStatus::Running,
                    request: None,
                    changes: Vec::new(),
                }));
            }
            ChatEvent::ToolCallFinished {
                call_id, result, ..
            } => {
                self.streaming = false;
                if let Some(row) = self.row(&call_id) {
                    row.status = match result {
                        ToolResult::Ok => ToolStatus::Done,
                        ToolResult::Failed(e) => ToolStatus::Refused(e.to_string()),
                        ToolResult::TimedOut => ToolStatus::TimedOut,
                    };
                }
            }
            ChatEvent::ApprovalRequested { request, view } => {
                // The request came from the call that just ended: the newest `request_apply` row
                // without a request.
                if let Some(row) = self.messages.iter_mut().rev().find_map(|m| match m {
                    Message::Tool(r) if r.tool == Some("request_apply") && r.request.is_none() => {
                        Some(r)
                    }
                    _ => None,
                }) {
                    row.request = Some(request.clone());
                    row.changes.clone_from(&view.proposal.changes);
                }
                // The same ask twice gives the same request: it waits once.
                if !self.requests.contains(&request) {
                    self.requests.push(request.clone());
                    self.unshown.push_back(request);
                }
            }
            ChatEvent::Error(e) => {
                self.busy = false;
                self.streaming = false;
                self.messages.push(Message::Notice(Notice::Turn(e)));
            }
            ChatEvent::Done(_) => {
                self.busy = false;
                self.streaming = false;
            }
            _ => {}
        }
    }

    fn row(&mut self, call_id: &str) -> Option<&mut ToolRow> {
        self.messages.iter_mut().rev().find_map(|m| match m {
            Message::Tool(r) if r.call_id == call_id => Some(r),
            _ => None,
        })
    }
}
