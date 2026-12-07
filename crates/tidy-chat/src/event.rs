//! What a turn gives the UI: a typed stream of events and the errors that end one.

use tidy_engine::tools::{RequestId, RequestView};
use tidy_engine::{ToolEffect, ToolError};

use crate::auth::AuthError;

/// Why a turn ended in an error. `Display` and `Debug` show the kind only: never a token, a
/// response body, a layout or text of the model (G17). A status is the one number a variant carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ChatError {
    /// Nobody is signed in, or the sign-in no longer works.
    #[error("sign-in required")]
    SignInRequired,
    /// The service refused the credential and a refresh did not help.
    #[error("the service refused the credential")]
    Unauthorized,
    /// The service kept answering 429 or 5xx until the retries ran out.
    #[error("the service is busy or down (status {0})")]
    Overloaded(u16),
    /// The plan's usage limit or the API quota is used up (`usage_limit_reached`,
    /// `usage_not_included` or `insufficient_quota`, which Codex CLI treats as final too).
    /// Retrying does not help.
    #[error("the usage limit or quota is used up")]
    QuotaExhausted,
    /// The service has no model by the configured name: an error code of `model_not_found`, or
    /// a 404 from the model endpoint. Another name is needed; retrying does not help.
    #[error("the service has no such model")]
    ModelNotFound,
    /// The service answered with another error status.
    #[error("the service answered with status {0}")]
    Http(u16),
    /// The model's stream carried an error event, or the response failed.
    #[error("the response failed")]
    ResponseFailed,
    /// The response stopped before it was complete (a token limit, a filter).
    #[error("the response was cut short")]
    Incomplete,
    /// The network failed before the answer started.
    #[error("the service could not be reached")]
    Network,
    /// The service did not answer in time, or went quiet in mid-stream.
    #[error("the service did not answer in time")]
    Timeout,
    /// The stream is not valid server-sent events or not a Responses event, or it ended before
    /// the response completed.
    #[error("the stream is malformed or ended early")]
    BadStream,
    /// More model rounds than [`Limits::max_rounds`](crate::Limits).
    #[error("too many model rounds in one turn")]
    RoundLimit,
    /// More tool calls than [`Limits::max_tool_calls`](crate::Limits).
    #[error("too many tool calls in one turn")]
    ToolLimit,
    /// The turn was cancelled.
    #[error("cancelled")]
    Cancelled,
    /// A turn is running already.
    #[error("a turn is already running")]
    TurnRunning,
    /// The tools could not be turned into a request (a schema that does not serialise).
    #[error("the tool list is not usable")]
    BadTools,
}

impl From<AuthError> for ChatError {
    fn from(e: AuthError) -> Self {
        match e {
            AuthError::SignInRequired => Self::SignInRequired,
            AuthError::Cancelled => Self::Cancelled,
            AuthError::TimedOut => Self::Timeout,
            AuthError::Server(s) => Self::Overloaded(s),
            _ => Self::Network,
        }
    }
}

/// How a tool call ended.
#[derive(Clone, PartialEq, Eq)]
pub enum ToolResult {
    /// The tool ran and returned a value (which went to the model, not to this event).
    Ok,
    /// The tool refused; the model saw this error as JSON.
    Failed(ToolError),
    /// The call took longer than [`Limits::tool_timeout`](crate::Limits).
    TimedOut,
}

/// What a finished turn used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnSummary {
    /// Requests to the model.
    pub rounds: u32,
    /// Tool calls run.
    pub tool_calls: u32,
}

/// One thing that happened in a turn, in order. The last event of a turn is [`ChatEvent::Done`]
/// or [`ChatEvent::Error`], and nothing follows it.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub enum ChatEvent {
    /// A piece of the assistant's text.
    TextDelta(String),
    /// The model called a tool; it is about to run. `effect` is `None` for a name tidy does not
    /// have (the model gets `unknown_tool` back).
    ToolCallStarted {
        call_id: String,
        name: String,
        effect: Option<ToolEffect>,
    },
    ToolCallFinished {
        call_id: String,
        name: String,
        result: ToolResult,
    },
    /// The model asked for a write and tidy filed a request. Nothing is written: show the
    /// approval sheet for `request`, which only the user can approve. `view` is tidy's own
    /// description of the plan.
    ApprovalRequested {
        request: RequestId,
        view: Box<RequestView>,
    },
    /// The turn ended in an error. The conversation is as it was before the turn.
    Error(ChatError),
    /// The turn ended. The conversation holds it.
    Done(TurnSummary),
}

impl std::fmt::Debug for ToolResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ok => f.write_str("Ok"),
            Self::Failed(e) => write!(f, "Failed({e:?})"),
            Self::TimedOut => f.write_str("TimedOut"),
        }
    }
}

impl std::fmt::Debug for ChatEvent {
    /// Kinds, names and ids tidy made. Not the text of the model, which may quote the phone.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TextDelta(t) => write!(f, "TextDelta(<{} bytes>)", t.len()),
            Self::ToolCallStarted { name, effect, .. } => {
                write!(f, "ToolCallStarted({}, {effect:?})", shown_name(name))
            }
            Self::ToolCallFinished { name, result, .. } => {
                write!(f, "ToolCallFinished({}, {result:?})", shown_name(name))
            }
            Self::ApprovalRequested { request, .. } => {
                write!(f, "ApprovalRequested({request:?})")
            }
            Self::Error(e) => write!(f, "Error({e:?})"),
            Self::Done(s) => write!(f, "Done({s:?})"),
        }
    }
}

/// A tool name as a log may show it: the name when it is one of tidy's, its length otherwise (a
/// model can call any name).
fn shown_name(name: &str) -> String {
    let known = tidy_engine::ModelTools::<()>::specs()
        .iter()
        .any(|s| s.name == name);
    if known {
        name.to_owned()
    } else {
        format!("<{} bytes>", name.len())
    }
}
