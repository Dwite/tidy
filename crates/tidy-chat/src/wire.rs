//! The Responses API stream events tidy acts on.
//!
//! Event names and fields follow the Codex CLI's parser (`codex-rs/codex-api/src/sse/responses.rs`
//! at `56f63e4`, `process_responses_event`): `response.output_text.delta` (`delta`),
//! `response.output_item.done` (`item`), `response.completed`, `response.incomplete` (reason in
//! `response.incomplete_details.reason`), `response.failed` (`response.error`) and `error`.
//! Every other event is ignored, as Codex ignores those it does not use (reasoning summaries,
//! argument deltas): the finished items carry the whole content.

use serde_json::Value;

use crate::event::ChatError;
use crate::sse::SseEvent;

/// What one event means to a turn.
#[derive(Clone, Debug, PartialEq)]
pub enum Wire {
    TextDelta(String),
    /// A finished output item: a message, a function call or a reasoning item.
    ItemDone(Value),
    /// The response is complete.
    Completed,
    /// Nothing to do.
    Ignore,
}

/// The type of an event: the `type` field of its data, else the SSE event name.
fn kind<'a>(ev: &'a SseEvent, data: &'a Value) -> Option<&'a str> {
    data.get("type")
        .and_then(Value::as_str)
        .or(ev.name.as_deref())
}

/// Read one event. `Err` ends the turn: a data line that is not JSON, or an error or failed
/// response event.
pub fn parse(ev: &SseEvent) -> Result<Wire, ChatError> {
    // A bare `[DONE]` is how the Chat Completions stream ends. Responses does not send it.
    if ev.data.trim() == "[DONE]" {
        return Ok(Wire::Ignore);
    }
    let data: Value = serde_json::from_str(&ev.data).map_err(|_| ChatError::BadStream)?;
    let Some(kind) = kind(ev, &data) else {
        return Ok(Wire::Ignore);
    };
    match kind {
        "response.output_text.delta" => Ok(data
            .get("delta")
            .and_then(Value::as_str)
            .map_or(Wire::Ignore, |d| Wire::TextDelta(d.to_owned()))),
        "response.output_item.done" => data
            .get("item")
            .filter(|i| i.is_object())
            .map(|i| Wire::ItemDone(i.clone()))
            .ok_or(ChatError::BadStream),
        "response.completed" => Ok(Wire::Completed),
        "response.incomplete" => Err(ChatError::Incomplete),
        "response.failed" | "error" => Err(ChatError::ResponseFailed),
        _ => Ok(Wire::Ignore),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(name: Option<&str>, data: &str) -> SseEvent {
        SseEvent {
            name: name.map(str::to_owned),
            data: data.to_owned(),
        }
    }

    #[test]
    fn the_events_a_turn_uses() {
        assert_eq!(
            parse(&ev(
                None,
                r#"{"type":"response.output_text.delta","delta":"Hi"}"#
            )),
            Ok(Wire::TextDelta("Hi".to_owned()))
        );
        assert_eq!(
            parse(&ev(
                Some("response.output_item.done"),
                r#"{"type":"response.output_item.done","item":{"type":"message"}}"#
            )),
            Ok(Wire::ItemDone(serde_json::json!({"type": "message"})))
        );
        assert_eq!(
            parse(&ev(None, r#"{"type":"response.completed","response":{}}"#)),
            Ok(Wire::Completed)
        );
    }

    #[test]
    fn the_event_name_stands_in_for_a_missing_type() {
        assert_eq!(
            parse(&ev(Some("response.completed"), "{}")),
            Ok(Wire::Completed)
        );
    }

    #[test]
    fn failures_end_the_turn() {
        assert_eq!(
            parse(&ev(
                None,
                r#"{"type":"response.failed","response":{"error":{"code":"x"}}}"#
            )),
            Err(ChatError::ResponseFailed)
        );
        assert_eq!(
            parse(&ev(None, r#"{"type":"error","error":{"code":"x"}}"#)),
            Err(ChatError::ResponseFailed)
        );
        assert_eq!(
            parse(&ev(None, r#"{"type":"response.incomplete","response":{}}"#)),
            Err(ChatError::Incomplete)
        );
    }

    #[test]
    fn unknown_events_are_ignored_and_bad_json_is_not() {
        assert_eq!(
            parse(&ev(
                None,
                r#"{"type":"response.reasoning_summary_text.delta"}"#
            )),
            Ok(Wire::Ignore)
        );
        assert_eq!(parse(&ev(None, "[DONE]")), Ok(Wire::Ignore));
        assert_eq!(parse(&ev(None, "{not json")), Err(ChatError::BadStream));
        assert_eq!(
            parse(&ev(None, r#"{"type":"response.output_item.done"}"#)),
            Err(ChatError::BadStream)
        );
    }
}
