//! O§14 PR 13: an MCP client files a change against the Demo phone, a human approves it from the
//! other side of a process boundary (a second queue handle on the same directory, nothing else
//! shared), and the Demo phone shows the change. Also deny, expiry and the stale-base refusal.
//!
//! The sim's own log of `setIconState` commands is the oracle for "nothing was sent".

mod common;

use std::time::Duration;

use common::{CALC, Phone, Scripted, TTL, World};
use serde_json::json;
use tidy_approve::{ApproveError, Decided, SystemHost, TtyConfirm, decide, pending};
use tidy_engine::tools::RequestId;
use tidy_engine::{ApprovalQueue, ToolError};

fn id(request: &str) -> RequestId {
    RequestId(request.to_owned())
}

#[tokio::test(start_paused = true)]
async fn a_filed_change_is_approved_by_the_other_process_and_the_demo_phone_shows_it() {
    let w = World::new().await;
    let before = w.calc_page();
    assert_ne!(before[0], CALC, "the app does not start at the front");

    let request = w.request_move().await;
    assert_eq!(w.state(&request).await, json!({"state": "pending"}));
    assert_eq!(w.phone.sends(), 0, "filing wrote nothing");

    // The human process sees it, with the lines the model side planned.
    let waiting = pending(&w.human).expect("the queue reads");
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].request, id(&request));

    let mut human = Scripted::says(true);
    let mut host = SystemHost::new();
    let done = decide(&w.human, &id(&request), &mut human, host.host())
        .await
        .expect("approves and applies");
    let Decided::Applied(report) = done else {
        panic!("the human said yes");
    };
    assert!(
        matches!(report.outcome, tidy_core::Outcome::Verified { .. }),
        "the write verified: {:?}",
        report.outcome
    );

    // What the human was shown is tidy's own plan, one line for the one move.
    assert_eq!(human.shown.len(), 1);
    assert_eq!(human.shown[0].len(), 1, "{:?}", human.shown);

    // The Demo phone, read with the sim's own model, shows the change.
    assert_eq!(w.phone.sends(), 1, "one setIconState");
    assert_eq!(w.calc_page()[0], CALC, "the app moved to the front");

    // The model side learns the outcome from the request file, not from shared memory.
    assert_eq!(
        w.state(&request).await,
        json!({"state": "done", "outcome": "verified"})
    );
    assert!(pending(&w.human).expect("reads").is_empty());

    // A second approval of the same request is refused, and nothing more is sent.
    let mut again = Scripted::says(true);
    let r = decide(&w.human, &id(&request), &mut again, host.host()).await;
    assert!(
        matches!(r, Err(ApproveError::Tool(ToolError::NotPending { .. }))),
        "{r:?}"
    );
    assert_eq!(w.phone.sends(), 1);
    assert_eq!(again.shown.len(), 0, "nothing was shown for it");

    // The model's next read of the layout shows the new order.
    let layout = w.call("read_layout", json!({})).await;
    let page = common::ok(&layout)["pages"]
        .as_array()
        .expect("pages")
        .iter()
        .find(|p| {
            p["items"]
                .as_array()
                .is_some_and(|i| i.iter().any(|i| i["id"] == CALC))
        })
        .cloned()
        .expect("the page");
    assert_eq!(page["items"][0]["id"], CALC);
}

#[tokio::test(start_paused = true)]
async fn a_human_who_says_no_denies_and_nothing_is_sent() {
    let w = World::new().await;
    let before = w.phone.pages();
    let request = w.request_move().await;

    let mut human = Scripted::says(false);
    let mut host = SystemHost::new();
    let done = decide(&w.human, &id(&request), &mut human, host.host())
        .await
        .expect("a no is an answer");
    assert!(matches!(done, Decided::Denied));
    assert_eq!(w.state(&request).await, json!({"state": "denied"}));
    assert_eq!(w.phone.sends(), 0);
    assert_eq!(w.phone.pages(), before);

    // A denied change can be asked for again: a new request.
    let again = w.request_move().await;
    assert_ne!(again, request);
}

#[tokio::test(start_paused = true)]
async fn a_pipe_cannot_approve() {
    let w = World::new().await;
    let request = w.request_move().await;

    // stdin is not a terminal: the prompt refuses, and the request is not left approved.
    let mut out = Vec::new();
    let mut pipe = TtyConfirm::new("apply 1\n".as_bytes(), &mut out, false);
    let mut host = SystemHost::new();
    let r = decide(&w.human, &id(&request), &mut pipe, host.host()).await;
    assert!(matches!(r, Err(ApproveError::NotATerminal)), "{r:?}");
    assert_eq!(w.state(&request).await, json!({"state": "denied"}));
    assert_eq!(w.phone.sends(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_person_at_a_terminal_types_the_phrase() {
    let w = World::new().await;
    let request = w.request_move().await;

    let mut out = Vec::new();
    let mut tty = TtyConfirm::new("apply 1\n".as_bytes(), &mut out, true);
    let mut host = SystemHost::new();
    let done = decide(&w.human, &id(&request), &mut tty, host.host())
        .await
        .expect("applies");
    assert!(matches!(done, Decided::Applied(_)));
    assert_eq!(w.phone.sends(), 1);
    assert_eq!(w.calc_page()[0], CALC);
    let shown = String::from_utf8(out).expect("text");
    assert!(shown.contains("apply 1"), "{shown}");
}

#[tokio::test(start_paused = true)]
async fn a_request_nobody_decided_expires_for_both_sides() {
    let w = World::new().await;
    let request = w.request_move().await;

    tokio::time::advance(TTL + Duration::from_secs(1)).await;

    assert_eq!(w.state(&request).await, json!({"state": "expired"}));
    assert!(pending(&w.human).expect("reads").is_empty());
    let mut human = Scripted::says(true);
    let mut host = SystemHost::new();
    let r = decide(&w.human, &id(&request), &mut human, host.host()).await;
    assert!(
        matches!(r, Err(ApproveError::Tool(ToolError::Expired))),
        "{r:?}"
    );
    assert_eq!(human.shown.len(), 0);
    assert_eq!(w.phone.sends(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_phone_that_changed_since_the_proposal_is_stale_and_never_re_based() {
    let w = World::new().await;
    let request = w.request_move().await;

    // Another writer reorders the phone after the model read it.
    w.phone.edit(|s| {
        let page = s
            .pages
            .iter_mut()
            .find(|p| p.slots.iter().any(|x| x.icon.id != CALC))
            .expect("a page");
        page.slots.reverse();
        for (n, slot) in page.slots.iter_mut().enumerate() {
            slot.cell = u8::try_from(n).expect("a cell");
        }
    });
    let after = w.phone.pages();

    let mut human = Scripted::says(true);
    let mut host = SystemHost::new();
    let r = decide(&w.human, &id(&request), &mut human, host.host()).await;
    assert!(
        matches!(r, Err(ApproveError::Tool(ToolError::Stale))),
        "{r:?}"
    );
    assert_eq!(human.shown.len(), 0, "no plan is shown for a stale base");
    assert_eq!(w.state(&request).await, json!({"state": "stale"}));
    assert_eq!(w.phone.sends(), 0);
    assert_eq!(w.phone.pages(), after);
}

/// The request file is data, not authority: a hand-edited `approved` state starts no write,
/// because only the approving process can mint an approval.
#[tokio::test(start_paused = true)]
async fn a_forged_approval_in_the_file_sends_nothing() {
    let w = World::new().await;
    let request = w.request_move().await;

    let path = w.dir.0.join(format!("{request}.json"));
    let text = std::fs::read_to_string(&path).expect("the request file");
    let forged = text.replace(
        r#""state":{"state":"pending"}"#,
        r#""state":{"state":"approved","via":"app_sheet"}"#,
    );
    assert_ne!(forged, text, "the edit applied");
    std::fs::write(&path, forged).expect("writes");

    // The file now says approved, but nothing can turn that into a write: the human side
    // lists nothing to decide, and a decision on it is refused.
    assert!(pending(&w.human).expect("reads").is_empty());
    let mut human = Scripted::says(true);
    let mut host = SystemHost::new();
    let r = decide(&w.human, &id(&request), &mut human, host.host()).await;
    assert!(
        matches!(r, Err(ApproveError::Tool(ToolError::NotPending { .. }))),
        "{r:?}"
    );
    assert_eq!(w.phone.sends(), 0);
}

/// Two model processes asking for the same change share one request, and one human decision
/// answers both.
#[tokio::test(start_paused = true)]
async fn two_model_processes_asking_for_one_change_share_one_request() {
    let w = World::new().await;
    let first = w.request_move().await;

    // A second MCP server process: its own tools and queue handle on the same directory.
    let other = tidy_engine::ModelTools::new(
        std::sync::Arc::clone(&w.phone),
        std::sync::Arc::new(tidy_engine::MemStore::new()),
        ApprovalQueue::open(&w.dir.0, TTL).expect("opens"),
    );
    let other_client = common::connect(other).await;
    let layout = common::call(&other_client, "read_layout", json!({})).await;
    let base = common::ok(&layout)["base"].clone();
    let page = common::ok(&layout)["pages"]
        .as_array()
        .expect("pages")
        .iter()
        .find(|p| {
            p["items"]
                .as_array()
                .is_some_and(|i| i.iter().any(|i| i["id"] == CALC))
        })
        .map(|p| p["page"].clone())
        .expect("a page");
    let proposed = common::call(
        &other_client,
        "propose",
        json!({"base": base, "ops": [
            {"op": "move", "item": CALC, "to": {"at": "page", "page": page, "position": 1}}
        ]}),
    )
    .await;
    let proposal = common::ok(&proposed)["proposal"].clone();
    let second = common::call(
        &other_client,
        "request_apply",
        json!({"proposal": proposal}),
    )
    .await;
    assert_eq!(common::ok(&second)["request"], json!(first));
    assert_eq!(pending(&w.human).expect("reads").len(), 1);
}

/// The queue never grows past its cap, whatever the model asks.
#[tokio::test(start_paused = true)]
async fn the_queue_stops_at_its_cap_across_processes() {
    let w = World::new().await;
    let layout = w.call("read_layout", json!({})).await;
    let base = common::ok(&layout)["base"].clone();
    let items: Vec<String> = common::ok(&layout)["pages"]
        .as_array()
        .expect("pages")
        .iter()
        .flat_map(|p| p["items"].as_array().cloned().unwrap_or_default())
        .filter(|i| i["kind"] == "app")
        .map(|i| i["id"].as_str().expect("an id").to_owned())
        .collect();
    // Distinct changes: each app pinned to each of the first cells.
    let mut filed = 0;
    let mut refused = 0;
    'asking: for cell in 0..4 {
        for item in &items {
            let proposed = w
                .call(
                    "propose",
                    json!({"base": base, "ops": [{"op": "pin", "item": item, "cell": cell}]}),
                )
                .await;
            if proposed.is_error == Some(true) {
                continue;
            }
            let proposal = common::ok(&proposed)["proposal"].clone();
            let r = w.call("request_apply", json!({"proposal": proposal})).await;
            if r.is_error == Some(true) {
                assert_eq!(r.structured_content.expect("body")["error"], "too_many");
                refused += 1;
                break 'asking;
            }
            filed += 1;
        }
    }
    assert_eq!(
        filed,
        tidy_engine::tools::MAX_REQUESTS,
        "the cap is the count"
    );
    assert_eq!(refused, 1, "the next distinct change is refused");
    let listed = w.human.try_requests().expect("reads");
    assert_eq!(listed.len(), tidy_engine::tools::MAX_REQUESTS);
    let _: &Phone = &w.phone;
}
