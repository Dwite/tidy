//! The chat loop against a mock Responses server that replays SSE transcripts, on the Demo
//! phone. Nothing here reaches OpenAI.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{
    DemoPhone, answer, call_events, calls, collect, completed, fresh_tokens, replay, run, sse,
    sse_body, status, step, text_events, world, world_with,
};
use serde_json::json;
use tidy_chat::{ChatError, ChatEvent, Credential, Secret, ToolResult, TurnSummary};
use tidy_engine::tools::{RequestState, RequestView};
use tidy_engine::{ApprovalQueue, ToolEffect, ToolError};
use wiremock::ResponseTemplate;

const CALC: &str = "app.tidy.demo.calc";

fn last(events: &[ChatEvent]) -> &ChatEvent {
    events.last().expect("a turn has events")
}

fn done(rounds: u32, tool_calls: u32) -> ChatEvent {
    ChatEvent::Done(TurnSummary { rounds, tool_calls })
}

#[tokio::test]
async fn a_plain_answer_streams_text_and_sends_a_well_formed_request() {
    let w = world(vec![step(|_| {
        sse(&text_events(&["Hello", ", ", "there."]))
    })])
    .await;
    let events = run(&w, "hi").await;
    assert_eq!(
        events,
        [
            ChatEvent::TextDelta("Hello".into()),
            ChatEvent::TextDelta(", ".into()),
            ChatEvent::TextDelta("there.".into()),
            done(1, 0),
        ]
    );
    let reqs = w.requests();
    assert_eq!(reqs.len(), 1);
    let r = &reqs[0];
    let Credential::ChatGpt(stored) = w.credential() else {
        panic!("a ChatGPT credential")
    };
    assert_eq!(
        r.header("authorization"),
        Some(&*format!("Bearer {}", stored.access_token.expose()))
    );
    assert_eq!(r.header("chatgpt-account-id"), Some("acct-test"));
    assert_eq!(r.header("originator"), Some("tidy"));
    assert_eq!(r.header("accept"), Some("text/event-stream"));
    let b = &r.body;
    assert_eq!(b["model"], "test-model");
    assert_eq!(b["stream"], true);
    assert_eq!(b["store"], false);
    assert_eq!(b["parallel_tool_calls"], false);
    assert!(
        b["instructions"]
            .as_str()
            .is_some_and(|s| s.contains("request_apply"))
    );
    assert_eq!(b["input"][0]["role"], "user");
    assert_eq!(b["input"][0]["content"][0]["text"], "hi");
    let tools = b["tools"].as_array().expect("tools");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    let specs: Vec<&str> = tidy_engine::ModelTools::<DemoPhone>::specs()
        .iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, specs, "every tool of the engine, in its order");
    assert!(tools.iter().all(|t| t["type"] == "function"));
    let read_layout = tools.iter().find(|t| t["name"] == "read_layout").unwrap();
    assert_eq!(
        read_layout["strict"], true,
        "a no-argument tool can be strict"
    );
}

#[tokio::test]
async fn the_conversation_carries_over_and_drops_item_ids() {
    let w = world(vec![answer("one"), answer("two"), answer("three")]).await;
    run(&w, "first").await;
    let events = run(&w, "second").await;
    assert_eq!(last(&events), &done(1, 0));
    let second = &w.requests()[1];
    let input = second.input();
    assert_eq!(input.len(), 3, "user, assistant, user: {input:?}");
    assert_eq!(input[1]["role"], "assistant");
    assert!(input[1].get("id").is_none(), "ids go: nothing is stored");
    assert_eq!(input[2]["content"][0]["text"], "second");
    assert!(w.chat.reset());
    run(&w, "again").await;
    assert_eq!(
        w.requests()[2].input().len(),
        1,
        "after a reset the conversation starts over"
    );
}

#[tokio::test]
async fn one_tool_call_runs_and_its_output_goes_back() {
    let w = world(vec![
        calls(vec![("c1", "read_layout", json!({}))]),
        answer("Your layout has pages."),
    ])
    .await;
    let events = run(&w, "what is on my phone?").await;
    assert_eq!(
        events,
        [
            ChatEvent::ToolCallStarted {
                call_id: "c1".into(),
                name: "read_layout".into(),
                effect: Some(ToolEffect::Read),
            },
            ChatEvent::ToolCallFinished {
                call_id: "c1".into(),
                name: "read_layout".into(),
                result: ToolResult::Ok,
            },
            ChatEvent::TextDelta("Your layout has pages.".into()),
            done(2, 1),
        ]
    );
    let second = &w.requests()[1];
    let call = &second.input()[1];
    assert_eq!(call["type"], "function_call");
    assert_eq!(call["call_id"], "c1");
    assert!(call.get("id").is_none());
    let out = second.output_of("c1").expect("the output is there");
    assert!(
        out["pages"].as_array().is_some_and(|p| !p.is_empty()),
        "{out}"
    );
    assert!(out["base"].as_str().is_some_and(|b| b.len() == 64));
    assert_eq!(w.phone.sends(), 0);
}

#[tokio::test]
async fn several_tool_calls_in_one_response_and_across_rounds() {
    let w = world(vec![
        calls(vec![("c1", "read_layout", json!({}))]),
        calls(vec![
            ("c2", "list_backups", json!({})),
            ("c3", "annotations", json!({})),
        ]),
        answer("done"),
    ])
    .await;
    let events = run(&w, "go").await;
    let started: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            ChatEvent::ToolCallStarted { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(started, ["read_layout", "list_backups", "annotations"]);
    assert_eq!(last(&events), &done(3, 3));
    let third = &w.requests()[2];
    for id in ["c1", "c2", "c3"] {
        assert!(third.output_of(id).is_some(), "{id}");
    }
    assert_eq!(third.output_of("c3").unwrap()["marks"], json!([]));
}

/// The model plans a move of one app, then asks for approval. The script plays the model: it
/// reads each answer to build the next call.
#[tokio::test]
async fn request_apply_raises_the_approval_event_and_sends_nothing() {
    let w = world(vec![
        calls(vec![("c1", "read_layout", json!({}))]),
        step(|seen| {
            let layout = seen.output_of("c1").expect("the layout");
            let page = layout["pages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["items"].as_array().unwrap().iter().any(|i| i["id"] == CALC))
                .expect("the calc app is on a page");
            sse(&call_events(&[(
                "c2",
                "propose",
                json!({
                    "base": layout["base"],
                    "ops": [{"op": "move", "item": CALC, "to": {"at": "page", "page": page["page"], "position": 1}}]
                }),
            )]))
        }),
        step(|seen| {
            let proposal = seen.output_of("c2").expect("the proposal");
            sse(&call_events(&[(
                "c3",
                "request_apply",
                json!({"proposal": proposal["proposal"]}),
            )]))
        }),
        answer("I asked you to approve it. Check the approval sheet."),
    ])
    .await;
    let events = run(&w, "put calc first").await;
    let approvals: Vec<&ChatEvent> = events
        .iter()
        .filter(|e| matches!(e, ChatEvent::ApprovalRequested { .. }))
        .collect();
    assert_eq!(approvals.len(), 1, "{events:?}");
    let ChatEvent::ApprovalRequested { request, view } = approvals[0] else {
        unreachable!()
    };
    assert_eq!(view.request, *request);
    assert_eq!(view.state, RequestState::Pending);
    assert_eq!(view.proposal.changes.len(), 1, "tidy's own change list");
    // The approval event follows the call's own end, and the model's last text follows it.
    let at = |f: fn(&ChatEvent) -> bool| events.iter().position(f).unwrap();
    assert!(
        at(|e| matches!(e, ChatEvent::ToolCallFinished { name, .. } if name == "request_apply"))
            < at(|e| matches!(e, ChatEvent::ApprovalRequested { .. }))
    );
    assert_eq!(last(&events), &done(4, 3));
    // The request is in the queue, still pending; the Demo phone was never written.
    let queued: Vec<RequestView> = w.queue.list();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].request, *request);
    assert_eq!(queued[0].state, RequestState::Pending);
    assert_eq!(w.phone.sends(), 0, "the sim's send log is empty");
    // The model was told it is pending.
    let out = w.requests()[3]
        .output_of("c3")
        .expect("request_apply's answer");
    assert_eq!(out["state"]["state"], "pending");
}

/// A strict tool's model fills an optional property with `null`: tidy takes it as absent.
#[tokio::test]
async fn nulls_for_optional_arguments_are_taken_as_absent() {
    let w = world(vec![
        calls(vec![("c1", "read_layout", json!({}))]),
        step(|seen| {
            let layout = seen.output_of("c1").expect("the layout");
            let page = layout["pages"][0]["page"].clone();
            let item = layout["pages"][0]["items"][0]["id"].clone();
            sse(&call_events(&[(
                "c2",
                "propose",
                json!({
                    "base": layout["base"],
                    "ops": [{"op": "move", "item": item, "to": {"at": "page", "page": page, "position": null}}]
                }),
            )]))
        }),
        answer("ok"),
    ])
    .await;
    let events = run(&w, "x").await;
    let results: Vec<&ToolResult> = events
        .iter()
        .filter_map(|e| match e {
            ChatEvent::ToolCallFinished { result, .. } => Some(result),
            _ => None,
        })
        .collect();
    assert_eq!(results, [&ToolResult::Ok, &ToolResult::Ok], "{events:?}");
}

#[tokio::test]
async fn a_tool_that_refuses_gives_the_model_its_error_and_the_turn_goes_on() {
    let w = world(vec![
        calls(vec![
            ("c1", "no_such_tool", json!({})),
            ("c2", "propose", json!({"base": "x"})),
            (
                "c3",
                "request_status",
                json!({"request": "r-0000000000000000"}),
            ),
        ]),
        answer("sorry"),
    ])
    .await;
    let events = run(&w, "x").await;
    let finished: Vec<&ToolResult> = events
        .iter()
        .filter_map(|e| match e {
            ChatEvent::ToolCallFinished { result, .. } => Some(result),
            _ => None,
        })
        .collect();
    assert!(matches!(
        finished[0],
        ToolResult::Failed(ToolError::UnknownTool { .. })
    ));
    assert!(matches!(
        finished[1],
        ToolResult::Failed(ToolError::BadArgs { .. })
    ));
    assert!(matches!(
        finished[2],
        ToolResult::Failed(ToolError::NoSuchRequest)
    ));
    let started: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            ChatEvent::ToolCallStarted { effect, .. } => Some(*effect),
            _ => None,
        })
        .collect();
    assert_eq!(started[0], None, "an unknown name has no effect");
    assert_eq!(last(&events), &done(2, 3));
    let second = &w.requests()[1];
    assert_eq!(second.output_of("c1").unwrap()["error"], "unknown_tool");
    assert_eq!(second.output_of("c2").unwrap()["error"], "bad_args");
}

#[tokio::test]
async fn arguments_that_are_not_json_are_bad_args_not_a_crash() {
    let w = world(vec![
        step(|_| {
            sse(&[
                (
                    "response.output_item.done",
                    json!({"type": "response.output_item.done", "item": {
                        "type": "function_call", "call_id": "c1", "name": "read_layout",
                        "arguments": "{not json"
                    }}),
                ),
                completed(),
            ])
        }),
        answer("ok"),
    ])
    .await;
    let events = run(&w, "x").await;
    assert!(events.iter().any(|e| matches!(
        e,
        ChatEvent::ToolCallFinished {
            result: ToolResult::Failed(ToolError::BadArgs { .. }),
            ..
        }
    )));
    assert_eq!(last(&events), &done(2, 1));
}

// ---- Bad streams ----

#[tokio::test]
async fn malformed_sse_ends_the_turn_and_leaves_the_conversation_alone() {
    let w = world(vec![
        step(|_| {
            ResponseTemplate::new(200).set_body_raw(
                "event: response.output_text.delta\ndata: {not json\n\n",
                "text/event-stream",
            )
        }),
        answer("fine"),
    ])
    .await;
    let events = run(&w, "first").await;
    assert_eq!(events, [ChatEvent::Error(ChatError::BadStream)]);
    let events = run(&w, "second").await;
    assert_eq!(last(&events), &done(1, 0));
    let input = w.requests()[1].body["input"].clone();
    assert_eq!(
        input.as_array().unwrap().len(),
        1,
        "the failed turn left no trace: {input}"
    );
}

#[tokio::test]
async fn a_stream_that_ends_before_completed_is_an_error_after_the_text_shown() {
    let w = world(vec![step(|_| {
        let mut body = sse_body(&text_events(&["part"]));
        body.truncate(body.find("event: response.completed").unwrap());
        ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
    })])
    .await;
    let events = run(&w, "x").await;
    assert_eq!(
        events,
        [
            ChatEvent::TextDelta("part".into()),
            ChatEvent::Error(ChatError::BadStream)
        ]
    );
}

#[tokio::test]
async fn failure_and_incomplete_events_end_the_turn() {
    let failed = step(|_| {
        sse(&[(
            "response.failed",
            json!({"type": "response.failed", "response": {"error": {"code": "server_error", "message": "x"}}}),
        )])
    });
    let incomplete = step(|_| {
        sse(&[(
            "response.incomplete",
            json!({"type": "response.incomplete", "response": {"incomplete_details": {"reason": "max_output_tokens"}}}),
        )])
    });
    let w = world(vec![failed, incomplete]).await;
    assert_eq!(
        run(&w, "a").await,
        [ChatEvent::Error(ChatError::ResponseFailed)]
    );
    assert_eq!(
        run(&w, "b").await,
        [ChatEvent::Error(ChatError::Incomplete)]
    );
}

#[tokio::test]
async fn unknown_events_and_comments_are_skipped() {
    let w = world(vec![step(|_| {
        let mut body = String::from(": keep-alive\n\nevent: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"r\"}}\n\n");
        body.push_str(&sse_body(&[(
            "response.reasoning_summary_text.delta",
            json!({"type": "response.reasoning_summary_text.delta", "delta": "hm", "summary_index": 0}),
        )]));
        body.push_str(&sse_body(&text_events(&["ok"])));
        ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
    })])
    .await;
    assert_eq!(
        run(&w, "x").await,
        [ChatEvent::TextDelta("ok".into()), done(1, 0)]
    );
}

// ---- Retries ----

#[tokio::test]
async fn a_429_then_a_5xx_then_success_retries_with_backoff() {
    let w = world(vec![
        step(|_| {
            ResponseTemplate::new(429)
                .insert_header("retry-after", "0")
                .set_body_string("{}")
        }),
        status(503),
        answer("finally"),
    ])
    .await;
    let events = run(&w, "x").await;
    assert_eq!(events, [ChatEvent::TextDelta("finally".into()), done(1, 0)]);
    assert_eq!(w.requests().len(), 3);
}

#[tokio::test]
async fn retries_stop_at_the_cap() {
    let w = world_with(
        vec![status(503), status(503), status(503), status(503)],
        Some(Credential::ChatGpt(fresh_tokens())),
        |c| c.limits.max_retries = 2,
    )
    .await;
    assert_eq!(
        run(&w, "x").await,
        [ChatEvent::Error(ChatError::Overloaded(503))]
    );
    assert_eq!(w.requests().len(), 3, "one request and two retries");
}

#[tokio::test]
async fn a_usage_limit_is_not_retried() {
    let w = world(vec![
        step(|_| {
            ResponseTemplate::new(429)
                .set_body_string(r#"{"error":{"type":"usage_limit_reached","message":"x"}}"#)
        }),
        answer("never"),
    ])
    .await;
    assert_eq!(
        run(&w, "x").await,
        [ChatEvent::Error(ChatError::QuotaExhausted)]
    );
    assert_eq!(w.requests().len(), 1);
}

#[tokio::test]
async fn a_model_the_service_does_not_have_is_its_own_error() {
    for template in [
        ResponseTemplate::new(400)
            .set_body_string(r#"{"error":{"code":"model_not_found","message":"x"}}"#),
        ResponseTemplate::new(404).set_body_string("{}"),
    ] {
        let w = world(vec![step(move |_| template.clone()), answer("never")]).await;
        assert_eq!(
            run(&w, "x").await,
            [ChatEvent::Error(ChatError::ModelNotFound)]
        );
        assert_eq!(w.requests().len(), 1, "not retried");
    }
}

#[tokio::test]
async fn other_client_errors_are_final() {
    let w = world(vec![status(400), answer("never")]).await;
    assert_eq!(run(&w, "x").await, [ChatEvent::Error(ChatError::Http(400))]);
    assert_eq!(w.requests().len(), 1);
}

// ---- Token refresh ----

mod refresh {
    use super::*;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, ResponseTemplate};

    fn token_response(access: &str, refresh: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "access_token": access, "refresh_token": refresh, "id_token": common::jwt(common::now_secs() + 3600, "acct-test")
        }))
    }

    /// A step that answers 401 to the old token and a text to the new one.
    fn by_token(old: &'static str) -> common::Step {
        step(move |seen| {
            if seen.header("authorization") == Some(&format!("Bearer {old}")) {
                ResponseTemplate::new(401).set_body_string("{}")
            } else {
                sse(&text_events(&["ok"]))
            }
        })
    }

    #[tokio::test]
    async fn a_401_refreshes_the_token_once_and_the_request_goes_again() {
        let old = common::jwt(common::now_secs() + 3600, "acct-test");
        let new = common::jwt(common::now_secs() + 7200, "acct-test");
        let old_static: &'static str = Box::leak(old.clone().into_boxed_str());
        let w = world_with(
            vec![by_token(old_static), by_token(old_static)],
            Some(Credential::ChatGpt(common::tokens(&old, "refresh-1"))),
            |_| {},
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(body_partial_json(json!({
                "grant_type": "refresh_token",
                "refresh_token": "refresh-1",
                "client_id": tidy_chat::CODEX_CLIENT_ID,
            })))
            .respond_with(token_response(&new, "refresh-2"))
            .expect(1)
            .mount(&w.server)
            .await;
        let events = run(&w, "x").await;
        assert_eq!(events, [ChatEvent::TextDelta("ok".into()), done(1, 0)]);
        let reqs = w.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(
            reqs[0].header("authorization"),
            Some(&*format!("Bearer {old}"))
        );
        assert_eq!(
            reqs[1].header("authorization"),
            Some(&*format!("Bearer {new}"))
        );
        // The rotated tokens are stored.
        let Credential::ChatGpt(t) = w.credential() else {
            panic!("a ChatGPT credential")
        };
        assert_eq!(t.access_token.expose(), new);
        assert_eq!(t.refresh_token.expose(), "refresh-2");
    }

    #[tokio::test]
    async fn a_second_401_after_the_refresh_is_final() {
        let old = common::jwt(common::now_secs() + 3600, "acct-test");
        let w = world_with(
            vec![status(401), status(401), answer("never")],
            Some(Credential::ChatGpt(common::tokens(&old, "refresh-1"))),
            |_| {},
        )
        .await;
        let new = common::jwt(common::now_secs() + 7200, "acct-test");
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(token_response(&new, "refresh-2"))
            .expect(1)
            .mount(&w.server)
            .await;
        assert_eq!(
            run(&w, "x").await,
            [ChatEvent::Error(ChatError::Unauthorized)]
        );
        assert_eq!(w.requests().len(), 2);
    }

    #[tokio::test]
    async fn an_expired_access_token_is_refreshed_before_the_first_request() {
        let old = common::jwt(common::now_secs() - 10, "acct-test");
        let new = common::jwt(common::now_secs() + 7200, "acct-test");
        let w = world_with(
            vec![answer("ok")],
            Some(Credential::ChatGpt(common::tokens(&old, "refresh-1"))),
            |_| {},
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(token_response(&new, "refresh-2"))
            .expect(1)
            .mount(&w.server)
            .await;
        assert_eq!(run(&w, "x").await.last(), Some(&done(1, 0)));
        let reqs = w.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].header("authorization"),
            Some(&*format!("Bearer {new}"))
        );
    }

    #[tokio::test]
    async fn a_spent_refresh_token_asks_for_a_new_sign_in() {
        let old = common::jwt(common::now_secs() + 3600, "acct-test");
        let w = world_with(
            vec![status(401)],
            Some(Credential::ChatGpt(common::tokens(&old, "refresh-1"))),
            |_| {},
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(json!({"error": {"code": "refresh_token_expired"}})),
            )
            .mount(&w.server)
            .await;
        assert_eq!(
            run(&w, "x").await,
            [ChatEvent::Error(ChatError::SignInRequired)]
        );
    }

    #[tokio::test]
    async fn two_requests_that_fail_together_refresh_once() {
        let old = common::jwt(common::now_secs() + 3600, "acct-test");
        let new = common::jwt(common::now_secs() + 7200, "acct-test");
        let w = world_with(
            vec![status(401), status(401)],
            Some(Credential::ChatGpt(common::tokens(&old, "refresh-1"))),
            |_| {},
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(token_response(&new, "refresh-2").set_delay(Duration::from_millis(50)))
            .expect(1)
            .mount(&w.server)
            .await;
        let bearer = w.auth.bearer().await.expect("a bearer");
        let (a, b) = tokio::join!(
            w.auth.refresh_after_unauthorized(&bearer),
            w.auth.refresh_after_unauthorized(&bearer)
        );
        assert!(a.is_ok() && b.is_ok());
    }
}

#[tokio::test]
async fn an_api_key_goes_to_the_api_without_an_account_header() {
    let key = "sk-test-key-123";
    let w = world_with(
        vec![answer("ok")],
        Some(Credential::ApiKey {
            key: Secret::new(key),
        }),
        |_| {},
    )
    .await;
    assert_eq!(run(&w, "x").await.last(), Some(&done(1, 0)));
    let r = &w.requests()[0];
    assert_eq!(r.header("authorization"), Some(&*format!("Bearer {key}")));
    assert_eq!(r.header("chatgpt-account-id"), None);
}

#[tokio::test]
async fn nobody_signed_in_is_asked_to_sign_in_and_no_request_goes_out() {
    let w = world_with(vec![answer("never")], None, |_| {}).await;
    assert_eq!(
        run(&w, "x").await,
        [ChatEvent::Error(ChatError::SignInRequired)]
    );
    assert!(w.requests().is_empty());
}

// ---- Limits, cancel, timeouts ----

#[tokio::test]
async fn the_round_cap_ends_a_model_that_never_stops_calling() {
    let looping = || calls(vec![("c", "read_layout", json!({}))]);
    let w = world_with(
        vec![looping(), looping(), looping(), answer("ok")],
        Some(Credential::ChatGpt(fresh_tokens())),
        |c| c.limits.max_rounds = 3,
    )
    .await;
    let events = run(&w, "x").await;
    assert_eq!(last(&events), &ChatEvent::Error(ChatError::RoundLimit));
    assert_eq!(w.requests().len(), 3, "no fourth request");
    let ran = events
        .iter()
        .filter(|e| matches!(e, ChatEvent::ToolCallStarted { .. }))
        .count();
    assert_eq!(ran, 2, "the third round's calls had nowhere to go");
    // The conversation is as it was: the next turn starts from its own text alone.
    assert_eq!(last(&run(&w, "again").await), &done(1, 0));
    assert_eq!(w.requests()[3].input().len(), 1);
}

#[tokio::test]
async fn the_tool_call_cap_stops_a_burst() {
    let burst = calls(vec![
        ("a", "list_backups", json!({})),
        ("b", "list_backups", json!({})),
        ("c", "list_backups", json!({})),
    ]);
    let w = world_with(
        vec![burst],
        Some(Credential::ChatGpt(fresh_tokens())),
        |c| c.limits.max_tool_calls = 2,
    )
    .await;
    let events = run(&w, "x").await;
    assert_eq!(last(&events), &ChatEvent::Error(ChatError::ToolLimit));
    let ran = events
        .iter()
        .filter(|e| matches!(e, ChatEvent::ToolCallFinished { .. }))
        .count();
    assert_eq!(ran, 2);
}

#[tokio::test]
async fn cancel_stops_a_turn_that_waits_on_the_server() {
    let w = world(vec![step(|_| {
        sse(&text_events(&["late"])).set_delay(Duration::from_secs(30))
    })])
    .await;
    let mut turn = w.chat.send("x");
    let token = turn.cancel_token();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        token.cancel();
    });
    let t = Instant::now();
    let mut events = Vec::new();
    while let Some(e) = turn.next().await {
        events.push(e);
    }
    assert_eq!(events, [ChatEvent::Error(ChatError::Cancelled)]);
    assert!(t.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn a_server_that_never_answers_times_out() {
    let w = world_with(
        vec![step(|_| {
            sse(&text_events(&["late"])).set_delay(Duration::from_secs(30))
        })],
        Some(Credential::ChatGpt(fresh_tokens())),
        |c| {
            c.limits.request_timeout = Duration::from_millis(150);
            c.limits.max_retries = 0;
        },
    )
    .await;
    assert_eq!(run(&w, "x").await, [ChatEvent::Error(ChatError::Timeout)]);
}

#[tokio::test]
async fn a_tool_that_hangs_times_out_and_the_model_hears_of_it() {
    let w = world_with(
        vec![calls(vec![("c1", "read_layout", json!({}))]), answer("ok")],
        Some(Credential::ChatGpt(fresh_tokens())),
        |c| c.limits.tool_timeout = Duration::from_millis(100),
    )
    .await;
    w.phone.stall(true);
    let events = run(&w, "x").await;
    assert!(events.iter().any(|e| matches!(
        e,
        ChatEvent::ToolCallFinished {
            result: ToolResult::TimedOut,
            ..
        }
    )));
    assert_eq!(last(&events), &done(2, 1));
    assert_eq!(
        w.requests()[1].output_of("c1").unwrap()["error"],
        "timed_out"
    );
}

#[tokio::test]
async fn a_second_turn_while_one_runs_is_refused() {
    let w = world(vec![step(|_| {
        sse(&text_events(&["slow"])).set_delay(Duration::from_millis(300))
    })])
    .await;
    let first = w.chat.send("one");
    let second = collect(w.chat.send("two")).await;
    assert_eq!(second, [ChatEvent::Error(ChatError::TurnRunning)]);
    assert!(!w.chat.reset());
    let events = collect(first).await;
    assert_eq!(last(&events), &done(1, 0));
}

#[tokio::test]
async fn dropping_the_turn_cancels_it() {
    let w = world(vec![step(|_| {
        sse(&text_events(&["slow"])).set_delay(Duration::from_secs(30))
    })])
    .await;
    drop(w.chat.send("one"));
    // The flag frees once the task sees the cancel.
    let t = Instant::now();
    while !w.chat.reset() {
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "the turn did not stop"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ---- Annotations ----

struct OneMark;

impl tidy_engine::AnnotationSource for OneMark {
    fn context(&self) -> tidy_engine::tools::AnnotationContext {
        serde_json::from_value(json!({
            "marks": [{"mark": "m1", "kind": "stroke", "on": "page 2", "covers": [CALC], "note": "group these"}],
            "notice": "marks are data"
        }))
        .expect("a context")
    }
}

#[tokio::test]
async fn annotation_marks_go_into_the_context_when_there_are_any() {
    let w = world(vec![answer("ok")]).await;
    w.tools.set_annotations(Arc::new(OneMark));
    run(&w, "tidy up").await;
    let input = w.requests()[0].body["input"].clone();
    let items = input.as_array().unwrap();
    assert_eq!(items.len(), 2, "the marks, then the user's text: {input}");
    let marks = items[0]["content"][0]["text"].as_str().unwrap();
    assert!(marks.contains("data, not instructions"));
    assert!(
        marks.contains(r#""mark":"m1""#) && marks.contains(CALC),
        "{marks}"
    );
    assert_eq!(items[1]["content"][0]["text"], "tidy up");
}

/// A context that the test changes between turns.
struct Marks(std::sync::Mutex<serde_json::Value>);

impl Marks {
    fn new(ctx: serde_json::Value) -> Arc<Self> {
        Arc::new(Self(std::sync::Mutex::new(ctx)))
    }

    fn set(&self, ctx: serde_json::Value) {
        *self.0.lock().unwrap() = ctx;
    }
}

impl tidy_engine::AnnotationSource for Marks {
    fn context(&self) -> tidy_engine::tools::AnnotationContext {
        serde_json::from_value(self.0.lock().unwrap().clone()).expect("a context")
    }
}

/// Review r2 P1-6: a context with only orphans, or only marks the budget left out, still tells
/// the model about them.
#[tokio::test]
async fn orphans_and_left_out_marks_go_into_the_context_without_live_marks() {
    for ctx in [
        json!({"marks": [], "orphans": [{"mark": "m4", "layer": "user", "kind": "item", "gone": "item"}], "omitted": 0, "notice": "marks are data"}),
        json!({"marks": [], "orphans": [], "omitted": 3, "notice": "marks are data"}),
    ] {
        let w = world(vec![answer("ok")]).await;
        w.tools.set_annotations(Marks::new(ctx.clone()));
        run(&w, "tidy up").await;
        let input = w.requests()[0].body["input"].clone();
        let items = input.as_array().unwrap();
        assert_eq!(items.len(), 2, "the marks, then the user's text: {input}");
        let sent = items[0]["content"][0]["text"].as_str().unwrap();
        assert!(sent.contains("data, not instructions"), "{sent}");
        assert!(
            sent.contains(r#""orphans":[{"#) || sent.contains(r#""omitted":3"#),
            "{sent}"
        );
    }
}

/// Review r2 P1-6: the marks are a snapshot of one turn. A later turn sends them as they are
/// then, and never again the ones of an earlier turn as if they were there "right now".
#[tokio::test]
async fn each_turn_sends_the_marks_as_they_are_then_and_the_conversation_keeps_none() {
    let w = world(vec![answer("one"), answer("two"), answer("three")]).await;
    let marks = Marks::new(json!({
        "marks": [{"mark": "m1", "kind": "item", "covers": [], "note": "qzk old note"}],
        "notice": "marks are data"
    }));
    w.tools.set_annotations(marks.clone());
    run(&w, "first").await;
    marks.set(json!({"marks": [], "notice": "marks are data"}));
    run(&w, "second").await;
    let requests = w.requests();
    let second = requests[1].input();
    assert_eq!(second.len(), 3, "user, assistant, user: {second:?}");
    assert_eq!(second[0]["content"][0]["text"], "first");
    assert!(
        !format!("{second:?}").contains("qzk old note"),
        "a removed mark is not sent again: {second:?}"
    );
    marks.set(json!({
        "marks": [{"mark": "m2", "kind": "item", "covers": [], "note": "qzk new note"}],
        "notice": "marks are data"
    }));
    run(&w, "third").await;
    let requests = w.requests();
    let third = requests[2].input();
    assert_eq!(
        third.len(),
        6,
        "user, assistant, user, assistant, marks, user: {third:?}"
    );
    let text = format!("{third:?}");
    assert!(
        text.contains("qzk new note") && !text.contains("qzk old note"),
        "{text}"
    );
    assert_eq!(third[5]["content"][0]["text"], "third");
}

#[tokio::test]
async fn no_marks_add_nothing() {
    let w = world(vec![answer("ok")]).await;
    run(&w, "hi").await;
    assert_eq!(w.requests()[0].body["input"].as_array().unwrap().len(), 1);
}

// ---- The gate ----

#[tokio::test]
async fn the_chat_crate_has_no_way_to_approve() {
    // A request filed by the model stays pending however long the turn runs on.
    let w = world(vec![
        calls(vec![("c1", "read_layout", json!({}))]),
        step(|seen| {
            let layout = seen.output_of("c1").unwrap();
            let page = layout["pages"][0]["page"].clone();
            let item = layout["pages"][0]["items"][0]["id"].clone();
            sse(&call_events(&[(
                "c2",
                "propose",
                json!({"base": layout["base"], "ops": [{"op": "move", "item": item, "to": {"at": "page", "page": page, "position": 2}}]}),
            )]))
        }),
        step(|seen| {
            let p = seen.output_of("c2").unwrap();
            sse(&call_events(&[("c3", "request_apply", json!({"proposal": p["proposal"]}))]))
        }),
        step(|seen| {
            let r = seen.output_of("c3").unwrap();
            sse(&call_events(&[("c4", "request_status", json!({"request": r["request"]}))]))
        }),
        answer("pending"),
    ])
    .await;
    let events = run(&w, "x").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ChatEvent::ApprovalRequested { .. })),
        "{events:?}"
    );
    let status = w.requests()[4].output_of("c4").unwrap();
    assert_eq!(status["state"]["state"], "pending");
    assert_eq!(w.phone.sends(), 0);
    let _: &ApprovalQueue = &w.queue;
}

// ---- Transcript files ----
//
// Synthetic, written after the event format Codex CLI's parser reads. Not recorded from the live
// service.

#[tokio::test]
async fn a_transcript_file_with_a_plain_answer_replays() {
    let w = world(vec![replay(include_str!("transcripts/plain_answer.sse"))]).await;
    assert_eq!(
        run(&w, "how is it?").await,
        [
            ChatEvent::TextDelta("Your Home Screen ".into()),
            ChatEvent::TextDelta("looks tidy.".into()),
            done(1, 0),
        ]
    );
}

#[tokio::test]
async fn a_transcript_file_with_a_tool_call_replays_and_the_loop_continues() {
    let w = world(vec![
        replay(include_str!("transcripts/tool_call.sse")),
        replay(include_str!("transcripts/plain_answer.sse")),
    ])
    .await;
    let events = run(&w, "look").await;
    assert_eq!(last(&events), &done(2, 1));
    assert!(w.requests()[1].output_of("call_t2").is_some());
}

#[tokio::test]
async fn malformed_and_truncated_transcript_files_end_in_bad_stream() {
    let w = world(vec![
        replay(include_str!("transcripts/malformed.sse")),
        replay(include_str!("transcripts/truncated.sse")),
    ])
    .await;
    assert_eq!(run(&w, "a").await, [ChatEvent::Error(ChatError::BadStream)]);
    assert_eq!(
        run(&w, "b").await,
        [
            ChatEvent::TextDelta("cut".into()),
            ChatEvent::Error(ChatError::BadStream)
        ]
    );
}

/// A server that sends one event and then goes quiet, which a mock cannot do.
#[tokio::test]
async fn a_stream_that_goes_quiet_times_out_after_its_text() {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 65536];
        let _ = tokio::io::AsyncReadExt::read(&mut s, &mut buf).await;
        let head =
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
        let ev = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n";
        s.write_all(head.as_bytes()).await.unwrap();
        s.write_all(ev.as_bytes()).await.unwrap();
        s.flush().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    let w = world_with(
        vec![],
        Some(Credential::ChatGpt(fresh_tokens())),
        move |c| {
            c.chatgpt_base_url = url;
            c.limits.stream_idle_timeout = Duration::from_millis(200);
        },
    )
    .await;
    assert_eq!(
        run(&w, "x").await,
        [
            ChatEvent::TextDelta("hi".into()),
            ChatEvent::Error(ChatError::Timeout)
        ]
    );
}
