//! G17 for tidy-chat: no `Debug` or `Display` text of a secret, a sign-in, an error or an event
//! shows a token, a key, a PKCE verifier, an authorization code, a state value, model text, a
//! tool's text, an app id of the layout or the phone's UDID.
//!
//! The oracle is a substring search. Every secret and every free-text field below holds the mark
//! `qzk`, which nothing else in the output holds. The lists of error variants are written out, so
//! a new variant needs a line here.

mod common;

use std::fmt::{Debug, Display};

use common::{answer, call_events, calls, run, sse, step, world};
use serde_json::json;
use tidy_chat::{
    Auth, AuthError, Bearer, ChatError, ChatEvent, ChatGptTokens, Credential, MemTokenStore, Pkce,
    Secret, StoreError, ToolResult, TurnSummary,
};
use tidy_engine::ToolError;

const MARK: &str = "qzk";

fn clean(name: &str, v: &dyn Debug) {
    for s in [format!("{v:?}"), format!("{v:#?}")] {
        assert!(!s.contains(MARK), "{name} leaks: {s}");
    }
}

fn clean_display(name: &str, v: &(impl Display + Debug)) {
    clean(name, v);
    let s = v.to_string();
    assert!(!s.contains(MARK), "{name} leaks in Display: {s}");
}

fn tokens() -> ChatGptTokens {
    ChatGptTokens {
        access_token: Secret::new("qzk-access"),
        refresh_token: Secret::new("qzk-refresh"),
        id_token: Some(Secret::new("qzk-id")),
        account_id: Some("qzk-account".to_owned()),
        expires_at: Some(4_000_000_000),
    }
}

#[test]
fn secrets_and_credentials_print_nothing() {
    clean("Secret", &Secret::new("qzk-secret"));
    clean("ChatGptTokens", &tokens());
    clean("Credential ChatGpt", &Credential::ChatGpt(tokens()));
    clean(
        "Credential ApiKey",
        &Credential::ApiKey {
            key: Secret::new("sk-qzk"),
        },
    );
    clean(
        "MemTokenStore",
        &MemTokenStore::with(Credential::ChatGpt(tokens())),
    );
    let v = format!("qzk{}", "a".repeat(50));
    clean("Pkce", &Pkce::from_verifier(&v).expect("valid"));
}

#[tokio::test]
async fn auth_bearer_and_sign_in_print_nothing() {
    let store = std::sync::Arc::new(MemTokenStore::with(Credential::ChatGpt(tokens())));
    let w = world(vec![]).await;
    let auth = Auth::new(store, common::auth_config(&w.server)).unwrap();
    clean("Auth", &auth);
    let b: Bearer = auth.bearer().await.expect("a bearer");
    clean("Bearer", &b);
    let sign_in = auth.begin_sign_in().await.unwrap();
    // Its URL and its redirect port are not in its `Debug`; the URL holds the state.
    let dbg = format!("{sign_in:?}");
    assert!(
        !dbg.contains("state=") && !dbg.contains("code_challenge"),
        "{dbg}"
    );
    assert!(!dbg.contains(sign_in.auth_url()), "{dbg}");
    assert!(!dbg.contains("127.0.0.1"), "{dbg}");
}

#[test]
fn error_texts_name_the_kind_only() {
    // Status codes and nothing else are in any variant; a mark cannot get in. The point is that
    // each variant prints, and that the printed text carries no payload from a response.
    for e in [
        AuthError::SignInRequired,
        AuthError::Denied,
        AuthError::TimedOut,
        AuthError::Cancelled,
        AuthError::NoPort,
        AuthError::Network,
        AuthError::Server(500),
        AuthError::BadResponse,
        AuthError::BadApiKey,
        AuthError::NoRandom,
        AuthError::Store(StoreError::Corrupt),
        AuthError::Store(StoreError::Refused("the Keychain failed")),
    ] {
        clean_display("AuthError", &e);
    }
    for e in [
        ChatError::SignInRequired,
        ChatError::Unauthorized,
        ChatError::Overloaded(503),
        ChatError::QuotaExhausted,
        ChatError::Http(400),
        ChatError::ResponseFailed,
        ChatError::Incomplete,
        ChatError::Network,
        ChatError::Timeout,
        ChatError::BadStream,
        ChatError::RoundLimit,
        ChatError::ToolLimit,
        ChatError::Cancelled,
        ChatError::TurnRunning,
        ChatError::BadTools,
    ] {
        clean_display("ChatError", &e);
    }
}

#[test]
fn events_print_kinds_and_ids_not_text() {
    let bad = ToolError::BadArgs {
        reason: "qzk-reason".to_owned(),
    };
    for ev in [
        ChatEvent::TextDelta("qzk text of the model".to_owned()),
        ChatEvent::ToolCallStarted {
            call_id: "qzk-call".to_owned(),
            name: "qzk-tool-name".to_owned(),
            effect: None,
        },
        ChatEvent::ToolCallFinished {
            call_id: "qzk-call".to_owned(),
            name: "qzk-tool-name".to_owned(),
            result: ToolResult::Failed(bad),
        },
        ChatEvent::Error(ChatError::BadStream),
        ChatEvent::Done(TurnSummary {
            rounds: 1,
            tool_calls: 0,
        }),
    ] {
        clean("ChatEvent", &ev);
    }
}

/// A whole turn on the Demo phone: its layout, the app ids and the UDID reach the model and
/// the tools, and none of them reaches an event's `Debug`.
#[tokio::test]
async fn a_turn_on_the_demo_phone_leaks_no_layout_into_events() {
    let w = world(vec![
        calls(vec![("c1", "read_layout", json!({}))]),
        step(|seen| {
            let layout = seen.output_of("c1").expect("the layout");
            let id = layout["pages"][0]["items"][0]["id"].clone();
            let page = layout["pages"][0]["page"].clone();
            sse(&call_events(&[(
                "c2",
                "propose",
                json!({"base": layout["base"], "ops": [{"op": "move", "item": id, "to": {"at": "page", "page": page, "position": 2}}]}),
            )]))
        }),
        step(|seen| {
            let p = seen.output_of("c2").expect("the proposal");
            sse(&call_events(&[("c3", "request_apply", json!({"proposal": p["proposal"]}))]))
        }),
        answer("done"),
    ])
    .await;
    let events = run(&w, "tidy it").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ChatEvent::ApprovalRequested { .. }))
    );
    // The layout really did flow through the loop.
    let out = w.requests()[1].output_of("c1").unwrap().to_string();
    assert!(
        out.contains("app.tidy.demo"),
        "the oracle has something to find"
    );
    let udid = common::DemoPhone::new();
    let udid = tidy_core::Device::info(&udid).udid.as_str().to_owned();
    for ev in &events {
        for s in [format!("{ev:?}"), format!("{ev:#?}")] {
            assert!(!s.contains("app.tidy"), "an app id in {s}");
            assert!(!s.contains(&udid), "the UDID in {s}");
        }
    }
    clean("Chat", &w.chat);
}
