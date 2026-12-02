//! The one error type of every tool. It is part of the tool contract: a surface returns it to
//! the model as JSON, with its fields.
//!
//! The JSON may carry text a model gave or the phone holds (a bad argument, an id): the model
//! needs it to fix its call, and it is data there. `Debug` and `Display`, which reach logs, show
//! the kind of error only, never a field that can hold such text (G17).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::view::{RequestId, RequestState};

#[derive(Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum ToolError {
    #[error("no tool has that name")]
    UnknownTool { name: String },
    #[error("the arguments do not parse")]
    BadArgs { reason: String },
    #[error("read the layout first")]
    NotRead,
    /// The phone or the session changed since the base the caller planned on.
    #[error("the layout changed since that read; read it again")]
    StaleBase { current: String },
    #[error("the layout is view-only: tidy cannot write it")]
    ViewOnly,
    #[error("no such proposal")]
    NoSuchProposal,
    #[error("no such request")]
    NoSuchRequest,
    /// Edit op number `op` (from 1) does not apply.
    #[error("op {op} does not apply")]
    Edit { op: usize, reason: String },
    #[error("too many items of one kind; finish or drop some first")]
    TooMany { what: String },
    /// The request is not in a state that allows this step.
    #[error("the request is {state:?}")]
    NotPending {
        request: RequestId,
        state: RequestState,
    },
    /// The request was made for another phone.
    #[error("the request is for another phone")]
    OtherPhone,
    /// The phone no longer holds the state the request was planned on. Never re-based.
    #[error("the phone changed since the request was planned; plan again on a fresh read")]
    Stale,
    #[error("the request expired")]
    Expired,
    #[error("the phone did not answer")]
    Device { reason: String },
    #[error("the phone's reply does not decode")]
    Decode { reason: String },
    #[error("the local store failed")]
    Store { reason: String },
}

impl std::fmt::Debug for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ToolError({self})")
    }
}

impl ToolError {
    pub(crate) fn device(e: &tidy_core::DeviceError) -> Self {
        Self::Device {
            reason: e.to_string(),
        }
    }

    pub(crate) fn decode(e: &tidy_core::DecodeError) -> Self {
        Self::Decode {
            reason: e.to_string(),
        }
    }

    pub(crate) fn store(e: &crate::StoreError) -> Self {
        Self::Store {
            reason: e.to_string(),
        }
    }
}
