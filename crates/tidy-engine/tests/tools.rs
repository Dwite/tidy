//! The tools layer (O§9) on the fake SpringBoard: the model side never sends, a request moves
//! only by a human, and an approval binds the phone state the proposal was planned on.
//!
//! The sim's own log of `setIconState` commands is the oracle for "nothing was sent".

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use common::{SimPhone, demo_phone, now, uuids};
use serde_json::{Value, json};
use tidy_engine::tools::{
    DEFAULT_TTL, ProposalId, ProposeArgs, RequestId, RequestState, RequestView, WriteSettings,
};
use tidy_engine::{
    ApplyError, ApprovalQueue, ApprovalVia, Grant, Host, HumanTools, MemBackups, MemStore,
    ModelTools, ToolEffect, ToolError,
};
use tidy_sim::SimDevice;

type Human = HumanTools<SimPhone, MemBackups, MemStore>;

fn human_on(p: Arc<SimPhone>, queue: ApprovalQueue) -> Human {
    HumanTools::new(
        p,
        MemBackups::new(),
        Arc::new(MemStore::new()),
        queue,
        WriteSettings {
            reply_wait: Duration::from_secs(3),
            ..WriteSettings::default()
        },
    )
}

/// The Demo phone with each widget on a page of its own, so every page can take a write (the
/// runner's tests use it the same way).
fn human() -> (Arc<SimPhone>, Human) {
    let p = Arc::new(common::phone(tidy_sim::Quirks::ios27_2()));
    (p.clone(), human_on(p, ApprovalQueue::default()))
}

/// The JSON a tool returned, as a typed view.
fn view<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).expect("the tool's output parses as its view")
}

/// The app every write test moves: the last of its page.
const CALC: &str = "app.tidy.demo.calc";

/// Read the layout and plan one move: [`CALC`] to the front of its page.
async fn proposed(m: &ModelTools<SimPhone>) -> ProposalId {
    let layout = m.read_layout().await.expect("reads");
    let page = layout
        .pages
        .iter()
        .find(|p| p.items.iter().any(|i| i.id == CALC))
        .expect("the app is on a page")
        .page;
    let p = m
        .propose(ProposeArgs {
            base: layout.base,
            ops: vec![view(json!({
                "op": "move",
                "item": CALC,
                "to": {"at": "page", "page": page, "position": 1}
            }))],
        })
        .expect("the move plans");
    assert_eq!(p.changes.len(), 1, "one change: {:?}", p.changes);
    p.proposal
}

async fn requested(m: &ModelTools<SimPhone>) -> RequestId {
    let id = proposed(m).await;
    let r = m.request_apply(&id).expect("files");
    assert_eq!(r.state, RequestState::Pending);
    r.request
}

fn state(m: &ModelTools<SimPhone>, id: &RequestId) -> RequestState {
    m.request_status(id).expect("the request exists").state
}

async fn run(h: &Human, g: Grant) -> Result<tidy_engine::Report, ApplyError> {
    let mut ids = uuids();
    h.apply(
        g,
        Host {
            page_ids: &mut ids,
            now: &now,
            stop_after: None,
        },
    )
    .await
}

/// Move `id` to the front of its page: another writer, on the phone.
fn to_front(d: &mut SimDevice, id: &str) {
    let p = d
        .state_mut()
        .pages
        .iter_mut()
        .find(|p| p.slots.iter().any(|s| s.icon.id == id))
        .expect("the app is on a page");
    let at = p
        .slots
        .iter()
        .position(|s| s.icon.id == id)
        .expect("the app is on that page");
    let slot = p.slots.remove(at);
    p.slots.insert(0, slot);
    for (n, s) in p.slots.iter_mut().enumerate() {
        s.cell = u8::try_from(n).expect("a page cell");
    }
}

#[test]
fn every_tool_has_a_stable_name_and_object_schemas() {
    let specs = ModelTools::<SimPhone>::specs();
    let names: Vec<&str> = specs.iter().map(|s| s.name).collect();
    assert_eq!(
        names,
        [
            "read_layout",
            "propose",
            "describe_proposal",
            "request_apply",
            "request_status",
            "list_backups",
            "annotations",
        ]
    );
    for s in specs {
        assert_eq!(s.input_schema["type"], "object", "{} input", s.name);
        assert_eq!(s.output_schema["type"], "object", "{} output", s.name);
        assert!(!s.description.is_empty(), "{}", s.name);
    }
    let asks: Vec<&str> = specs
        .iter()
        .filter(|s| s.effect == ToolEffect::RequestsHumanApproval)
        .map(|s| s.name)
        .collect();
    assert_eq!(asks, ["request_apply"]);
}

/// The tool schemas as `tests/golden/tool_schemas.json` holds them: a renamed field, variant or
/// tool shows in the diff. `TIDY_BLESS=1 cargo test -p tidy-engine --test tools` writes the file
/// again.
#[test]
fn tool_schemas_match_the_golden_file() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/tool_schemas.json");
    let now = serde_json::to_string_pretty(ModelTools::<SimPhone>::specs()).unwrap() + "\n";
    if std::env::var_os("TIDY_BLESS").is_some() {
        std::fs::write(&path, &now).unwrap();
    }
    let golden = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        golden.replace("\r\n", "\n") == now,
        "the tool schemas changed; check the change and run with TIDY_BLESS=1"
    );
}

/// A proposal has one id: other spellings of its number are no id.
#[tokio::test(start_paused = true)]
async fn a_proposal_id_has_one_spelling() {
    let (_, h) = human();
    let m = h.model();
    let id = proposed(m).await;
    assert_eq!(id.0, "p1");
    m.describe_proposal(&id).expect("its own id");
    for other in ["p01", "p+1", "P1", "p1 ", "p", "1", "p١"] {
        let found = m.describe_proposal(&ProposalId(other.to_owned()));
        assert!(matches!(found, Err(ToolError::NoSuchProposal)), "{other}");
    }
}

#[tokio::test(start_paused = true)]
async fn calls_parse_at_the_boundary() {
    let (_, h) = human();
    let m = h.model();
    let e = m.call("apply", json!({})).await.expect_err("no such tool");
    assert!(matches!(e, ToolError::UnknownTool { .. }), "{e:?}");
    let e = m
        .call("read_layout", json!({"force": true}))
        .await
        .expect_err("an unknown field");
    assert!(matches!(e, ToolError::BadArgs { .. }), "{e:?}");
    let e = m
        .call("propose", json!({"base": "x", "ops": []}))
        .await
        .expect_err("nothing read yet");
    assert_eq!(e, ToolError::NotRead);
    let e = m
        .call("request_status", json!({"request": "r-0000000000000000"}))
        .await
        .expect_err("no request");
    assert_eq!(e, ToolError::NoSuchRequest);
    // The error goes to the model as JSON, tagged by kind.
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        json!({"error": "no_such_request"})
    );
}

/// A model session over the Demo phone that calls every tool, the planning tools with every edit
/// op, sends nothing: the sim's log has no `setIconState`, and the runner made no send call.
#[tokio::test(start_paused = true)]
async fn a_model_session_never_sends() {
    never_sends(demo_phone()).await;
}

/// The same session on the Demo phone with each widget on a page of its own. The Demo itself
/// takes no write (validation refuses its widget pages), so only this phone shows that the
/// model side could not send even where a write would go through.
#[tokio::test(start_paused = true)]
async fn a_model_session_never_sends_to_a_writable_phone() {
    never_sends(common::phone(tidy_sim::Quirks::ios27_2())).await;
}

async fn never_sends(p: SimPhone) {
    let p = Arc::new(p);
    let m = ModelTools::new(
        p.clone(),
        Arc::new(MemStore::new()),
        ApprovalQueue::default(),
    );
    let mut called = BTreeSet::new();
    // Every output is a JSON object: MCP's `structuredContent` takes nothing else.
    let mut call = async |name: &'static str, args: Value| {
        called.insert(name);
        let out = m.call(name, args).await;
        if let Ok(v) = &out {
            assert!(v.is_object(), "{name} gave {v}");
        }
        out
    };

    let layout: tidy_engine::tools::LayoutView =
        view(call("read_layout", Value::Null).await.expect("reads"));
    let base = layout.base.clone();
    let ops = json!([
        {"op": "move", "item": "app.tidy.demo.music", "to": {"at": "page", "page": 3, "position": null}},
        {"op": "move", "item": "app.tidy.demo.calc", "to": {"at": "dock", "position": 1}},
        {"op": "move", "item": "app.tidy.demo.books", "to": {"at": "new_page", "page": 4}},
        {"op": "move", "item": "app.tidy.demo.chat", "to": {"at": "folder", "folder": "folder:1"}},
        {"op": "to_library", "item": "app.tidy.demo.stocks"},
        {"op": "create_folder", "item": "app.tidy.demo.health", "onto": "app.tidy.demo.wallet", "name": "Money"},
        {"op": "rename_folder", "folder": "folder:1", "name": "Office"},
        {"op": "dissolve_folder", "folder": "folder:2"},
        {"op": "pin", "item": "app.tidy.demo.podcasts", "cell": 5},
        {"op": "unpin", "item": "app.tidy.demo.podcasts"}
    ]);
    let proposal: tidy_engine::tools::ProposalView = view(
        call("propose", json!({"base": base, "ops": ops}))
            .await
            .expect("every op applies"),
    );
    assert!(proposal.changes.len() >= 8, "{:?}", proposal.changes);
    let e = call(
        "propose",
        json!({"base": "0".repeat(64), "ops": [{"op": "unpin", "item": "x"}]}),
    )
    .await
    .expect_err("another base");
    assert!(matches!(e, ToolError::StaleBase { ref current } if *current == base));
    call("describe_proposal", json!({"proposal": proposal.proposal}))
        .await
        .expect("describes");
    let r: RequestView = view(
        call("request_apply", json!({"proposal": proposal.proposal}))
            .await
            .expect("files"),
    );
    assert_eq!(r.state, RequestState::Pending);
    let again: RequestView = view(
        call("request_apply", json!({"proposal": proposal.proposal}))
            .await
            .expect("files"),
    );
    assert_eq!(again.request, r.request, "one pending request per proposal");
    let status: RequestView = view(
        call("request_status", json!({"request": r.request}))
            .await
            .expect("reads"),
    );
    assert_eq!(status.state, RequestState::Pending);
    call("list_backups", Value::Null).await.expect("lists");
    call("annotations", json!({})).await.expect("reads");

    let all: BTreeSet<&str> = ModelTools::<SimPhone>::specs()
        .iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(called, all, "the test calls every tool");
    assert_eq!(p.sends(), 0, "no setIconState reached the phone");
    assert_eq!(p.send_calls(), 0, "no send was even tried");
}

#[tokio::test(start_paused = true)]
async fn pending_approved_done_writes_once() {
    let (p, h) = human();
    let id = requested(h.model()).await;
    let g = h
        .approve(&id, ApprovalVia::AppSheet)
        .await
        .expect("approves");
    assert_eq!(
        state(h.model(), &id),
        RequestState::Approved {
            via: ApprovalVia::AppSheet
        }
    );
    assert_eq!(p.sends(), 0, "approving sends nothing");
    let e = h
        .approve(&id, ApprovalVia::CliTty)
        .await
        .expect_err("approved once");
    assert!(matches!(e, ToolError::NotPending { .. }), "{e:?}");

    let report = run(&h, g).await.expect("runs");
    assert!(
        matches!(report.outcome, tidy_core::Outcome::Verified { .. }),
        "{:?}",
        report.outcome
    );
    assert_eq!(p.sends(), 1);
    assert_eq!(
        state(h.model(), &id),
        RequestState::Done {
            outcome: "verified".to_owned()
        }
    );
    assert!(
        p.shape().pages.iter().any(|page| page[0] == CALC),
        "the phone holds the plan"
    );
    let backups = view::<tidy_engine::tools::BackupList>(
        h.model().call("list_backups", Value::Null).await.unwrap(),
    )
    .backups;
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].apply, id.0, "the request names the journal");
    assert_eq!(backups[0].kind, "apply");
    assert_eq!(backups[0].ended.as_deref(), Some("verified"));
}

#[tokio::test(start_paused = true)]
async fn pending_denied_never_writes() {
    let (p, h) = human();
    let id = requested(h.model()).await;
    assert_eq!(h.deny(&id).expect("denies").state, RequestState::Denied);
    let e = h
        .approve(&id, ApprovalVia::AppSheet)
        .await
        .expect_err("denied");
    assert!(matches!(e, ToolError::NotPending { .. }), "{e:?}");
    assert_eq!(state(h.model(), &id), RequestState::Denied);
    assert_eq!(p.sends(), 0);
}

#[tokio::test(start_paused = true)]
async fn pending_expires_without_a_human() {
    let (p, h) = human();
    let id = requested(h.model()).await;
    tokio::time::advance(
        DEFAULT_TTL
            .checked_sub(Duration::from_secs(1))
            .expect("over 1 s"),
    )
    .await;
    assert_eq!(state(h.model(), &id), RequestState::Pending);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(state(h.model(), &id), RequestState::Expired);
    let e = h
        .approve(&id, ApprovalVia::AppSheet)
        .await
        .expect_err("expired");
    assert_eq!(e, ToolError::Expired);
    assert_eq!(p.sends(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_approval_not_used_in_time_expires() {
    let (p, h) = human();
    let id = requested(h.model()).await;
    let g = h.approve(&id, ApprovalVia::CliTty).await.expect("approves");
    tokio::time::advance(DEFAULT_TTL).await;
    let e = run(&h, g).await.expect_err("too late");
    assert!(matches!(e, ApplyError::Expired), "{e:?}");
    assert_eq!(state(h.model(), &id), RequestState::Expired);
    assert_eq!(p.sends(), 0);
}

/// A write that starts 1 ms before its approval's time runs out takes longer than that: the
/// request leaves the approval's clock when the write starts, so a write that ran is `done` and
/// never `expired`.
#[tokio::test(start_paused = true)]
async fn a_write_that_outlives_the_approval_time_ends_done() {
    let (p, h) = human();
    let id = requested(h.model()).await;
    let g = h
        .approve(&id, ApprovalVia::AppSheet)
        .await
        .expect("approves");
    tokio::time::advance(
        DEFAULT_TTL
            .checked_sub(Duration::from_millis(1))
            .expect("over 1 ms"),
    )
    .await;
    let report = run(&h, g).await.expect("runs");
    assert!(
        matches!(report.outcome, tidy_core::Outcome::Verified { .. }),
        "{:?}",
        report.outcome
    );
    assert_eq!(p.sends(), 1);
    assert_eq!(
        state(h.model(), &id),
        RequestState::Done {
            outcome: "verified".to_owned()
        }
    );
}

/// While the write runs the request reads `applying`: here the write stops as a crash would,
/// after its first effects, and the request stays there with no clock to end it.
#[tokio::test(start_paused = true)]
async fn a_running_write_reads_applying() {
    let (_, h) = human();
    let id = requested(h.model()).await;
    let g = h.approve(&id, ApprovalVia::CliTty).await.expect("approves");
    let mut ids = uuids();
    let e = h
        .apply(
            g,
            Host {
                page_ids: &mut ids,
                now: &now,
                stop_after: Some(2),
            },
        )
        .await
        .expect_err("stops");
    assert!(matches!(e, ApplyError::Stopped(_)), "{e:?}");
    let applying = RequestState::Applying {
        via: ApprovalVia::CliTty,
    };
    assert_eq!(state(h.model(), &id), applying);
    tokio::time::advance(DEFAULT_TTL * 2).await;
    assert_eq!(state(h.model(), &id), applying, "no deadline");
    assert!(
        h.deny(&id).is_err(),
        "a write that started cannot be denied"
    );
}

/// The human withdraws an approval before its write starts: the grant sends nothing.
#[tokio::test(start_paused = true)]
async fn an_approved_request_can_be_denied_before_its_write() {
    let (p, h) = human();
    let id = requested(h.model()).await;
    let g = h
        .approve(&id, ApprovalVia::AppSheet)
        .await
        .expect("approves");
    assert_eq!(h.deny(&id).expect("denies").state, RequestState::Denied);
    let e = run(&h, g).await.expect_err("denied");
    assert!(
        matches!(
            e,
            ApplyError::Tool(ToolError::NotPending {
                state: RequestState::Denied,
                ..
            })
        ),
        "{e:?}"
    );
    assert_eq!(state(h.model(), &id), RequestState::Denied);
    assert_eq!(p.sends(), 0);
}

/// The grant shows tidy's own lines from the approving side's plan: the lines the model saw.
#[tokio::test(start_paused = true)]
async fn the_grant_shows_tidys_own_lines() {
    let (_, h) = human();
    let id = requested(h.model()).await;
    let proposal = h.model().request_status(&id).unwrap().proposal;
    let g = h
        .approve(&id, ApprovalVia::AppSheet)
        .await
        .expect("approves");
    assert_eq!(g.changes(), proposal.changes.as_slice());
    assert_eq!(g.changes().len(), 1, "one move");
}

/// Two proposals of the same change, asked for many times, make one request.
#[tokio::test(start_paused = true)]
async fn one_change_makes_one_request() {
    let (_, h) = human();
    let m = h.model();
    let first = requested(m).await;
    for _ in 0..40 {
        let again = proposed(m).await;
        assert_eq!(m.request_apply(&again).expect("files").request, first);
    }
    assert_eq!(h.requests().len(), 1);
}

/// A model read between the approval and the write is one more look at the phone: it voids the
/// proofs of every session on the phone (O§6), and the runner reads again at its own look, so
/// the write still lands, once.
#[tokio::test(start_paused = true)]
async fn a_model_read_does_not_spoil_an_approved_write() {
    let (p, h) = human();
    let id = requested(h.model()).await;
    let g = h
        .approve(&id, ApprovalVia::AppSheet)
        .await
        .expect("approves");
    h.model().read_layout().await.expect("the model reads");
    let report = run(&h, g).await.expect("runs");
    assert!(
        matches!(report.outcome, tidy_core::Outcome::Verified { .. }),
        "{:?}",
        report.outcome
    );
    assert_eq!(p.sends(), 1);
}

/// Another writer moved an app while the request waited: approving refuses, and the request
/// goes `stale` for good.
#[tokio::test(start_paused = true)]
async fn pending_goes_stale_when_the_phone_changed() {
    let (p, h) = human();
    let id = requested(h.model()).await;
    to_front(p.sim().device_mut(), "app.tidy.demo.calendar");
    let e = h
        .approve(&id, ApprovalVia::AppSheet)
        .await
        .expect_err("the phone changed");
    assert_eq!(e, ToolError::Stale);
    assert_eq!(state(h.model(), &id), RequestState::Stale);
    let e = h
        .approve(&id, ApprovalVia::AppSheet)
        .await
        .expect_err("stale is final");
    assert!(matches!(e, ToolError::NotPending { .. }), "{e:?}");
    assert_eq!(p.sends(), 0);
}

/// The phone changed to exactly the proposal's target: the plan on the fresh read is the same
/// draft, but the request is bound to the state it was planned on, so it is refused and not
/// re-based.
#[tokio::test(start_paused = true)]
async fn a_changed_base_is_refused_even_when_the_draft_matches() {
    let (p, h) = human();
    let id = requested(h.model()).await;
    to_front(p.sim().device_mut(), CALC);
    let e = h
        .approve(&id, ApprovalVia::AppSheet)
        .await
        .expect_err("the phone changed");
    assert_eq!(e, ToolError::Stale);
    assert_eq!(state(h.model(), &id), RequestState::Stale);
    assert_eq!(p.sends(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_request_for_another_phone_is_refused() {
    let queue = ApprovalQueue::default();
    let a = Arc::new(demo_phone());
    let mut other = tidy_sim::fixture::demo();
    "0000000b-00000000000000bb".clone_into(&mut other.udid);
    let b = Arc::new(SimPhone::new(other, tidy_sim::Quirks::ios27_2()));
    let on_a = ModelTools::new(a.clone(), Arc::new(MemStore::new()), queue.clone());
    let h = human_on(b.clone(), queue);
    let id = requested(&on_a).await;
    let e = h
        .approve(&id, ApprovalVia::AppSheet)
        .await
        .expect_err("another phone");
    assert_eq!(e, ToolError::OtherPhone);
    assert_eq!(state(&on_a, &id), RequestState::Pending);
    assert_eq!(a.sends() + b.sends(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_request_carries_the_proposal() {
    let (_, h) = human();
    let m = h.model();
    let pid = proposed(m).await;
    let r = m.request_apply(&pid).expect("files");
    let shown = &h.requests()[0];
    assert_eq!(shown.request, r.request);
    assert_eq!(shown.proposal.proposal, pid);
    assert_eq!(
        shown.proposal.changes,
        m.describe_proposal(&pid).expect("exists").changes
    );
    assert!(
        shown.proposal.changes[0].contains("\"app.tidy.demo.calc\""),
        "tidy's own line quotes the id: {:?}",
        shown.proposal.changes
    );
}

/// The app plugs its annotation model in after the tools exist; the model's clone sees it.
#[tokio::test(start_paused = true)]
async fn annotations_come_from_the_source_set_last() {
    use tidy_engine::tools::AnnotationContext;

    /// One stroke, in the form the core writes (`tidy_core::annot::AnnotationContext`).
    struct OneMark;
    impl tidy_engine::AnnotationSource for OneMark {
        fn context(&self) -> AnnotationContext {
            serde_json::from_value(json!({
                "schema": tidy_core::annot::SCHEMA,
                "notice": tidy_engine::tools::NOTICE,
                "marks": [{
                    "mark": "m1", "layer": "user", "kind": "stroke", "on": "page 2",
                    "rect": {"x": 0.5, "y": 1.0, "w": 2.0, "h": 1.5}, "closed": true,
                    "covers": [CALC], "note": "group these"
                }],
                "orphans": [{"mark": "m2", "layer": "user", "kind": "item", "gone": "item"}],
                "omitted": 0
            }))
            .expect("the core's form")
        }
    }

    let (_, h) = human();
    let model = h.model().clone();
    let none = model.call("annotations", Value::Null).await.expect("reads");
    assert_eq!(none["marks"], json!([]));
    h.model().set_annotations(Arc::new(OneMark));
    let one = model.call("annotations", Value::Null).await.expect("reads");
    let mark = &one["marks"][0];
    assert_eq!(mark["mark"], "m1");
    assert_eq!(mark["kind"], "stroke");
    assert_eq!(mark["on"], "page 2");
    assert_eq!(mark["layer"], "user");
    assert_eq!(mark["covers"], json!([CALC]));
    assert_eq!(mark["note"], "group these");
    assert_eq!(mark["closed"], true);
    assert_eq!(
        mark["rect"],
        json!({"x": 0.5, "y": 1.0, "w": 2.0, "h": 1.5})
    );
    assert_eq!(mark["tone"], Value::Null, "a field with no value is null");
    assert_eq!(one["orphans"][0]["gone"], "item");
    assert_eq!(one["schema"], tidy_core::annot::SCHEMA);
}

/// Review r2 P2-3: the view writes `null` for every field the core leaves out, so a context the
/// core fitted to its budget came out at 92,297 bytes. The budget holds for the view's JSON.
#[test]
fn a_full_context_keeps_to_the_budget_as_the_tool_writes_it() {
    use tidy_core::annot::{
        AnnotationKind, Annotations, DEFAULT_CONTEXT_BYTES, GridRect, MAX_MARKS_PER_LAYER,
        MAX_NOTE_BYTES, Note,
    };
    use tidy_engine::tools::AnnotationContext;

    let layout = tidy_core::Layout::new(
        Arc::new(tidy_core::Grid::default()),
        Arc::new(Vec::new()),
        Vec::new(),
    )
    .expect("an empty layout");
    let mut notes = Annotations::new();
    let region = |i: usize| AnnotationKind::Region {
        on: tidy_core::Surface::Dock,
        rect: GridRect::new(0.0, 0.0, 1.0, 1.0).expect("a rect"),
        note: Some(Note::new(&"n".repeat(MAX_NOTE_BYTES - i % 7)).expect("a note")),
        tone: tidy_core::Tone::Keep,
    };
    for i in 0..MAX_MARKS_PER_LAYER {
        notes.add_user(region(i)).expect("room");
        notes.add_assistant(region(i), None).expect("room");
    }
    let naive = AnnotationContext::from_core(
        &notes.context(&layout, &tidy_core::annot::ContextLimits::default()),
    )
    .expect("the core's form");
    let naive = serde_json::to_string(&naive).expect("JSON").len();
    assert!(
        naive > DEFAULT_CONTEXT_BYTES,
        "the case under test: the core's budget alone does not hold ({naive} bytes)"
    );
    let base = Some("ab".repeat(32));
    let view = AnnotationContext::of(&notes, &layout, base.as_deref());
    let json = serde_json::to_string(&view).expect("JSON");
    assert!(
        json.len() <= DEFAULT_CONTEXT_BYTES,
        "{} bytes over a budget of {DEFAULT_CONTEXT_BYTES}",
        json.len()
    );
    assert!(view.omitted > 0, "the budget left marks out and says so");
    assert!(
        json.len() > DEFAULT_CONTEXT_BYTES * 3 / 4,
        "the budget is used, not thrown away: {} bytes",
        json.len()
    );
    assert_eq!(
        view.marks.len() + usize::try_from(view.omitted).expect("small"),
        2 * MAX_MARKS_PER_LAYER,
        "every mark is sent or counted"
    );
    assert_eq!(view.base, base);

    let few = AnnotationContext::of(&Annotations::new(), &layout, None);
    assert_eq!(few.omitted, 0);
    assert_eq!(few.schema, tidy_core::annot::SCHEMA);
}
