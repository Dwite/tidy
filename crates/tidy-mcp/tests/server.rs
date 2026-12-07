//! The MCP server over an in-process pipe, against the Demo phone: it lists exactly the model
//! tools with their schemas, reads, plans and files a request through a client, and never sends.
//! (Approval needs the human side: `tidy-approve`'s tests drive the whole flow.)

mod common;

use std::sync::Arc;

use common::{CALC, DemoPhone, TempDir, call, connect, ok, tools_on};
use serde_json::{Value, json};
use tidy_engine::{ModelTools, ToolEffect};

type Tools = ModelTools<DemoPhone>;

fn schema_json(m: &rmcp::model::JsonObject) -> Value {
    Value::Object(m.clone())
}

#[tokio::test]
async fn it_lists_exactly_the_model_tools_with_their_schemas() {
    let dir = TempDir::new("mcp-list");
    let phone = Arc::new(DemoPhone::new());
    let client = connect(tools_on(&phone, &dir.0)).await;

    let listed = client.list_all_tools().await.expect("lists");
    let specs = Tools::specs();
    assert_eq!(listed.len(), specs.len());
    assert_eq!(listed.len(), 7, "seven model tools, no more");
    for (tool, spec) in listed.iter().zip(specs) {
        assert_eq!(tool.name, spec.name);
        assert_eq!(tool.description.as_deref(), Some(spec.description));
        assert_eq!(
            schema_json(&tool.input_schema),
            spec.input_schema,
            "{}",
            spec.name
        );
        assert_eq!(
            schema_json(tool.output_schema.as_deref().expect("an output schema")),
            spec.output_schema,
            "{}",
            spec.name
        );
        // Each input schema is the strict shape the table builds: a closed object.
        assert_eq!(spec.input_schema["type"], "object", "{}", spec.name);
        assert_eq!(
            spec.input_schema["additionalProperties"],
            json!(false),
            "{}",
            spec.name
        );
        let read_only = tool.annotations.as_ref().and_then(|a| a.read_only_hint);
        assert_eq!(
            read_only,
            Some(spec.effect != ToolEffect::RequestsHumanApproval),
            "{}",
            spec.name
        );
    }
    // No tool can approve, apply or restore: the names say it, the table is the model's.
    for t in &listed {
        for banned in ["approve", "deny", "reject", "apply_now", "restore", "send"] {
            assert!(!t.name.starts_with(banned), "a model tool named {}", t.name);
        }
    }
    assert!(listed.iter().any(|t| t.name == "request_apply"));
    client.cancel().await.expect("the client stops");
}

#[tokio::test]
async fn read_propose_and_request_leave_the_phone_alone() {
    let dir = TempDir::new("mcp-flow");
    let phone = Arc::new(DemoPhone::new());
    let client = connect(tools_on(&phone, &dir.0)).await;

    let layout = call(&client, "read_layout", json!({})).await;
    let layout = ok(&layout);
    let base = layout["base"].as_str().expect("a base").to_owned();
    assert_eq!(base.len(), 64);
    let page = layout["pages"]
        .as_array()
        .expect("pages")
        .iter()
        .find(|p| {
            p["items"]
                .as_array()
                .is_some_and(|i| i.iter().any(|i| i["id"] == CALC))
        })
        .map(|p| p["page"].clone())
        .expect("the app is on a page");

    let proposed = call(
        &client,
        "propose",
        json!({"base": base, "ops": [
            {"op": "move", "item": CALC, "to": {"at": "page", "page": page, "position": 1}}
        ]}),
    )
    .await;
    let proposed = ok(&proposed);
    let proposal = proposed["proposal"].as_str().expect("an id").to_owned();
    assert_eq!(proposed["changes"].as_array().expect("lines").len(), 1);

    // The view of the same proposal again.
    let again = call(&client, "describe_proposal", json!({"proposal": proposal})).await;
    assert_eq!(ok(&again)["changes"], proposed["changes"]);

    let requested = call(&client, "request_apply", json!({"proposal": proposal})).await;
    let requested = ok(&requested);
    assert_eq!(requested["state"], json!({"state": "pending"}));
    let request = requested["request"]
        .as_str()
        .expect("a request id")
        .to_owned();

    // The same change asked twice is the same request.
    let twice = call(&client, "request_apply", json!({"proposal": proposal})).await;
    assert_eq!(ok(&twice)["request"], json!(request));

    let status = call(&client, "request_status", json!({"request": request})).await;
    assert_eq!(ok(&status)["state"], json!({"state": "pending"}));

    // Nothing else the model can call reaches the phone.
    for (name, args) in [
        ("list_backups", json!({})),
        ("annotations", json!({})),
        ("read_layout", json!({})),
    ] {
        ok(&call(&client, name, args).await);
    }
    assert_eq!(phone.sends(), 0, "the sim logged no setIconState");

    // The request is a file in the shared directory, which names no UDID.
    let files: Vec<_> = std::fs::read_dir(&dir.0)
        .expect("the queue dir")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    assert_eq!(files.len(), 1, "one request, one file");
    let text = std::fs::read_to_string(&files[0]).expect("the request file");
    let udid = tidy_sim::fixture::demo_device().udid().to_owned();
    assert!(!text.contains(&udid), "the request file holds no UDID");
    assert_eq!(
        files[0].file_stem().and_then(|s| s.to_str()),
        Some(request.as_str())
    );
    client.cancel().await.expect("the client stops");
}

#[tokio::test]
async fn a_failed_tool_is_an_error_result_a_model_can_read() {
    let dir = TempDir::new("mcp-errors");
    let phone = Arc::new(DemoPhone::new());
    let client = connect(tools_on(&phone, &dir.0)).await;

    // Plan before reading: the structured error says so.
    let r = call(
        &client,
        "propose",
        json!({"base": "0".repeat(64), "ops": []}),
    )
    .await;
    assert_eq!(r.is_error, Some(true));
    assert_eq!(r.structured_content, Some(json!({"error": "not_read"})));

    // A stale base names the current one.
    ok(&call(&client, "read_layout", json!({})).await);
    let r = call(
        &client,
        "propose",
        json!({"base": "0".repeat(64), "ops": []}),
    )
    .await;
    assert_eq!(r.is_error, Some(true));
    let body = r.structured_content.expect("a body");
    assert_eq!(body["error"], "stale_base");
    assert_eq!(body["current"].as_str().map(str::len), Some(64));

    // A field no tool takes is refused at the boundary.
    let r = call(
        &client,
        "request_status",
        json!({"request": "r-0", "extra": 1}),
    )
    .await;
    assert_eq!(r.is_error, Some(true));
    assert_eq!(r.structured_content.expect("a body")["error"], "bad_args");

    // A request nobody filed.
    let r = call(
        &client,
        "request_status",
        json!({"request": "r-0000000000000000"}),
    )
    .await;
    assert_eq!(r.is_error, Some(true));
    assert_eq!(
        r.structured_content.expect("a body")["error"],
        "no_such_request"
    );

    // A tool the server does not have: still an answer, never a write.
    let r = call(&client, "approve_request", json!({"request": "r-0"})).await;
    assert_eq!(r.is_error, Some(true));
    assert_eq!(phone.sends(), 0);
    client.cancel().await.expect("the client stops");
}
