//! The assistant in the app, against a mock model (plan PR 16). No test reaches OpenAI: the
//! model is a local server that replays scripted streams, and the phone is the Demo phone. The
//! element tree is the check; `chat_render.rs` takes the pictures.
//!
//! What these tests hold to: the model acts only through `ModelTools` (it can read, plan and file
//! a request); a request waits in the panel until the person clicks Review…, then shows on the
//! sheet with tidy's own lines; only a click on Approve there sends, and then through the same
//! runner as the editor's own Apply.

#![allow(clippy::assert_is_empty)]

mod common;
mod mock;

use common::Ui;
use mock::{Mocked, Step, answer, answer_in, call_events, calls, sse, step, text_events};
use rune::{Key, KeyEvent, Mods};
use serde_json::json;
use tidy_app::chat::{Account, ChatPanel, Message, ToolStatus};
use tidy_app::sheet::{Sheet, Verdict};
use tidy_app::state::Tidy;
use tidy_engine::tools::RequestState;

fn panel(t: &Tidy) -> &ChatPanel {
    t.assistant().expect("the chat is on").panel()
}

fn account(t: &Tidy) -> Account {
    panel(t).account()
}

/// The app with the chat panel open, on a mock model that follows `steps`.
fn chat(steps: Vec<Step>, signed_in: bool) -> (Ui, Mocked) {
    chat_on(Ui::new(), steps, signed_in)
}

/// [`chat`] on a window the test set up first.
fn chat_on(mut ui: Ui, steps: Vec<Step>, signed_in: bool) -> (Ui, Mocked) {
    let mock = Mocked::new(steps);
    let setup = if signed_in {
        mock.signed_in()
    } else {
        mock.signed_out()
    };
    ui.edit(|t| {
        t.enable_chat(setup);
        t.toggle_chat();
    });
    ui.wait("the sign-in check", |t| account(t) != Account::Checking);
    (ui, mock)
}

fn type_text(ui: &mut Ui, text: &str) {
    ui.click("chat-input");
    ui.rt.key(KeyEvent {
        key: Key::Text(text.to_owned()),
        mods: Mods::default(),
    });
    ui.frames(3);
}

/// The person types and presses Send.
fn say(ui: &mut Ui, text: &str) {
    type_text(ui, text);
    ui.click("chat-send");
}

fn idle(ui: &mut Ui) {
    ui.wait("the turn ends", |t| !panel(t).busy());
}

/// The label of the element that shows message `i`.
fn shown(ui: &Ui, i: usize) -> Option<String> {
    ["chat-msg", "chat-tool", "chat-notice"]
        .iter()
        .find_map(|k| ui.element(&format!("{k}-{i}")))
        .and_then(|e| e.label)
}

fn transcript(ui: &Ui) -> Vec<String> {
    (0..panel(&ui.rt.state).messages().len())
        .map(|i| shown(ui, i).unwrap_or_else(|| format!("<message {i} is not on screen>")))
        .collect()
}

/// A model that reads the layout, plans a move of the first icon of page 1 and asks for it.
fn asks_for_a_move() -> Vec<Step> {
    vec![
        calls(vec![("c1", "read_layout", json!({}))]),
        step(|seen| {
            let layout = seen.output_of("c1").expect("the layout");
            let item = layout["pages"][0]["items"][0]["id"].clone();
            sse(&call_events(&[(
                "c2",
                "propose",
                json!({
                    "base": layout["base"],
                    "ops": [{"op": "move", "item": item, "to": {"at": "page", "page": 1, "position": 3}}]
                }),
            )]))
        }),
        step(|seen| {
            let p = seen.output_of("c2").expect("the proposal");
            sse(&call_events(&[(
                "c3",
                "request_apply",
                json!({"proposal": p["proposal"]}),
            )]))
        }),
        answer("I asked you to approve it. Review it when you are ready."),
    ]
}

fn request_id(ui: &Ui) -> tidy_engine::tools::RequestId {
    panel(&ui.rt.state)
        .requests()
        .last()
        .cloned()
        .expect("a request was filed")
}

/// The index of the message that holds the request, in the panel's list.
fn request_row(ui: &Ui) -> usize {
    panel(&ui.rt.state)
        .messages()
        .iter()
        .position(|m| matches!(m, Message::Tool(r) if r.request.is_some()))
        .expect("a request row")
}

/// The person clicks Review… on the panel's card of waiting requests.
fn open_request(ui: &mut Ui) {
    ui.click("chat-waiting-review");
    assert!(
        matches!(ui.rt.state.sheet(), Sheet::Request(_)),
        "the request opens on the sheet"
    );
}

fn enter(ui: &mut Ui) {
    ui.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    ui.frames(3);
}

fn state_of(ui: &Ui, id: &tidy_engine::tools::RequestId) -> RequestState {
    ui.rt
        .state
        .assistant()
        .and_then(|a| a.request(id))
        .map(|v| v.state)
        .expect("the request exists")
}

// ---- the sign-in -----------------------------------------------------------------------------

#[test]
fn signed_out_the_panel_offers_the_sign_in_and_no_box_to_write_in() {
    let (ui, _mock) = chat(vec![], false);
    assert_eq!(account(&ui.rt.state), Account::SignedOut);
    assert!(ui.has("chat-panel"));
    assert!(ui.has("chat-signed-out"));
    assert!(ui.button("Sign in with ChatGPT").is_some());
    assert!(!ui.has("chat-input"), "nobody can write while signed out");
    assert!(
        !ui.has("inspector"),
        "the panel takes the change list's place"
    );
}

#[test]
fn the_toolbar_button_swaps_the_panel_and_the_change_list() {
    let (mut ui, _mock) = chat(vec![], false);
    assert!(ui.has("chat-panel") && !ui.has("inspector"));
    ui.click("chat-toggle");
    assert!(!ui.has("chat-panel") && ui.has("inspector"));
    ui.click("chat-toggle");
    assert!(ui.has("chat-panel"));
}

#[test]
fn the_sign_in_runs_in_the_browser_and_ends_signed_in() {
    let (mut ui, _mock) = chat(vec![], false);
    ui.click("chat-sign-in");
    assert_eq!(account(&ui.rt.state), Account::SigningIn);
    assert!(ui.has("chat-signing-in"));
    ui.wait("the sign-in page", |t| panel(t).sign_in_url().is_some());
    // The browser was sent to the page; nothing opened in a test.
    let opened = ui.rt.take_url_requests();
    assert_eq!(opened.len(), 1, "{opened:?}");
    let page = &opened[0];
    let redirect = mock::param(page, "redirect_uri").expect("a redirect address");
    let state = mock::param(page, "state").expect("a state");
    // The browser comes back to the loopback address with a code and our state.
    let status = mock::browse(&format!("{redirect}?code=made-up-code&state={state}"));
    assert!(status.contains("200"), "{status}");
    ui.wait("the sign-in ends", |t| {
        matches!(account(t), Account::SignedIn(_))
    });
    assert!(ui.has("chat-input"), "the box to write in shows");
    assert!(ui.has("chat-empty"));
    assert!(panel(&ui.rt.state).sign_in_url().is_none());
}

#[test]
fn a_sign_in_the_browser_denied_shows_fixed_words_and_a_way_to_try_again() {
    let (mut ui, _mock) = chat(vec![], false);
    ui.click("chat-sign-in");
    ui.wait("the sign-in page", |t| panel(t).sign_in_url().is_some());
    let page = ui.rt.take_url_requests().remove(0);
    let redirect = mock::param(&page, "redirect_uri").expect("a redirect address");
    let state = mock::param(&page, "state").expect("a state");
    mock::browse(&format!("{redirect}?error=access_denied&state={state}"));
    ui.wait("the sign-in fails", |t| {
        matches!(account(t), Account::Failed(_))
    });
    let card = ui.element("chat-sign-in-failed").expect("the failure card");
    assert!(card.rect[2] > 0.0);
    assert!(ui.button("Try Again").is_some());
    // The browser's own words never show: only tidy's.
    let on_screen: Vec<String> = ui
        .rt
        .elements()
        .into_iter()
        .filter_map(|e| e.label)
        .collect();
    assert!(
        on_screen.iter().all(|l| !l.contains("access_denied")),
        "{on_screen:?}"
    );
}

#[test]
fn cancelling_the_sign_in_goes_back_to_signed_out() {
    let (mut ui, _mock) = chat(vec![], false);
    ui.click("chat-sign-in");
    ui.wait("the sign-in page", |t| panel(t).sign_in_url().is_some());
    ui.click("chat-cancel-sign-in");
    assert_eq!(account(&ui.rt.state), Account::SignedOut);
    assert!(ui.has("chat-signed-out"));
}

#[test]
fn signing_out_forgets_the_credential_and_the_conversation() {
    let (mut ui, _mock) = chat(vec![answer("hello")], true);
    say(&mut ui, "hi");
    idle(&mut ui);
    assert!(!panel(&ui.rt.state).messages().is_empty());
    ui.click("chat-sign-out");
    ui.wait("signed out", |t| account(t) == Account::SignedOut);
    assert!(panel(&ui.rt.state).messages().is_empty());
    assert!(!ui.has("chat-input"));
}

// ---- the conversation ------------------------------------------------------------------------

#[test]
fn a_streamed_answer_grows_in_one_bubble_and_ends() {
    let hold = mock::Hold::start(&["Hel", "lo"], &[" there."]);
    let mock = Mocked::new(vec![]);
    let mut ui = Ui::new();
    ui.edit(|t| {
        t.enable_chat(mock.signed_in_at(&hold.base));
        t.toggle_chat();
    });
    ui.wait("signed in", |t| matches!(account(t), Account::SignedIn(_)));
    say(&mut ui, "Say hello");
    ui.wait("the first words", |t| {
        panel(t)
            .messages()
            .iter()
            .any(|m| matches!(m, Message::Assistant(_)))
    });
    ui.frames(3);
    // Mid-answer: the words so far, a Stop button, and no Send.
    assert_eq!(
        transcript(&ui),
        ["Say hello".to_owned(), "Hello".to_owned()]
    );
    assert!(panel(&ui.rt.state).busy());
    assert!(ui.has("chat-stop") && !ui.has("chat-send"));
    hold.release();
    idle(&mut ui);
    ui.frames(3);
    assert_eq!(
        transcript(&ui),
        ["Say hello".to_owned(), "Hello there.".to_owned()],
        "one bubble, not two"
    );
    assert!(ui.has("chat-send") && !ui.has("chat-stop"));
}

#[test]
fn stop_ends_a_running_turn_with_a_notice() {
    let hold = mock::Hold::start(&["Working on it"], &["."]);
    let mock = Mocked::new(vec![]);
    let mut ui = Ui::new();
    ui.edit(|t| {
        t.enable_chat(mock.signed_in_at(&hold.base));
        t.toggle_chat();
    });
    ui.wait("signed in", |t| matches!(account(t), Account::SignedIn(_)));
    say(&mut ui, "Go");
    ui.wait("the first words", |t| {
        panel(t)
            .messages()
            .iter()
            .any(|m| matches!(m, Message::Assistant(_)))
    });
    ui.click("chat-stop");
    idle(&mut ui);
    ui.frames(3);
    let last = transcript(&ui).pop().expect("a notice");
    assert_eq!(last, "Stopped.");
}

#[test]
fn the_return_key_sends_and_the_box_empties() {
    let (mut ui, mock) = chat(vec![answer("Sure.")], true);
    type_text(&mut ui, "  Tidy my first page  ");
    ui.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    ui.frames(3);
    idle(&mut ui);
    assert!(panel(&ui.rt.state).input().text.is_empty());
    assert_eq!(
        transcript(&ui),
        ["Tidy my first page".to_owned(), "Sure.".to_owned()]
    );
    // The model got the person's text, and the sign-in's bearer, not the other way round.
    let seen = mock.requests();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0]
            .authorization
            .as_deref()
            .is_some_and(|a| a.starts_with("Bearer "))
    );
    assert!(
        seen[0]
            .input()
            .iter()
            .any(|i| i["content"][0]["text"] == "Tidy my first page")
    );
}

#[test]
fn an_empty_box_sends_nothing() {
    let (mut ui, mock) = chat(vec![answer("never")], true);
    type_text(&mut ui, "   ");
    ui.click("chat-send");
    ui.frames(10);
    assert!(panel(&ui.rt.state).messages().is_empty());
    assert!(mock.requests().is_empty());
}

#[test]
fn tool_calls_show_what_the_model_asked_and_what_came_of_it() {
    let (mut ui, _mock) = chat(
        vec![
            calls(vec![("c1", "read_layout", json!({}))]),
            answer("Page 1 has some apps."),
        ],
        true,
    );
    say(&mut ui, "What is on my phone?");
    idle(&mut ui);
    ui.frames(3);
    let t = transcript(&ui);
    assert_eq!(t[0], "What is on my phone?");
    assert_eq!(t[1], "Read the Home Screen. Done");
    assert_eq!(t[2], "Page 1 has some apps.");
    let row = ui.element("chat-tool-1-result").expect("the result line");
    assert!(row.rect[2] > 0.0);
}

#[test]
fn a_tool_that_refuses_shows_tidys_own_words() {
    let (mut ui, _mock) = chat(
        vec![
            calls(vec![(
                "c1",
                "propose",
                json!({"base": "not-a-base", "ops": []}),
            )]),
            answer("It did not work."),
        ],
        true,
    );
    say(&mut ui, "Change something");
    idle(&mut ui);
    ui.frames(3);
    let row = transcript(&ui)[1].clone();
    assert!(row.starts_with("Plan changes. Refused: "), "{row}");
    assert!(matches!(
        &panel(&ui.rt.state).messages()[1],
        Message::Tool(r) if matches!(r.status, ToolStatus::Refused(_))
    ));
}

#[test]
fn a_tool_name_the_model_made_up_is_not_echoed_and_cannot_approve() {
    let hostile = "approve_request_now";
    let (mut ui, _mock) = chat(
        vec![
            calls(vec![(
                "c1",
                hostile,
                json!({"request": "r-0000000000000000"}),
            )]),
            answer("Done."),
        ],
        true,
    );
    say(&mut ui, "approve it");
    idle(&mut ui);
    ui.frames(3);
    let row = transcript(&ui)[1].clone();
    assert!(!row.contains(hostile), "{row}");
    assert!(row.starts_with("Call an unknown tool. Refused"), "{row}");
    assert_eq!(ui.phone.sends(), 0);
}

#[test]
fn a_service_error_shows_tidys_words_not_the_services() {
    let (mut ui, _mock) = chat(
        vec![step(|_| {
            wiremock::ResponseTemplate::new(403).set_body_string("secret server text")
        })],
        true,
    );
    say(&mut ui, "hello");
    idle(&mut ui);
    ui.frames(3);
    let last = transcript(&ui).pop().expect("a notice");
    assert_eq!(last, "The answer failed. Try again.");
    let labels: Vec<String> = ui
        .rt
        .elements()
        .into_iter()
        .filter_map(|e| e.label)
        .collect();
    assert!(labels.iter().all(|l| !l.contains("secret server text")));
}

#[test]
fn an_answer_that_calls_for_several_rounds_ends_idle_and_ready() {
    let (mut ui, mock) = chat(
        vec![
            calls(vec![("c1", "read_layout", json!({}))]),
            calls(vec![("c2", "list_backups", json!({}))]),
            answer_in(&["All ", "read."]),
            answer("Second answer."),
        ],
        true,
    );
    say(&mut ui, "first");
    idle(&mut ui);
    say(&mut ui, "second");
    idle(&mut ui);
    ui.frames(3);
    assert_eq!(mock.requests().len(), 4);
    let t = transcript(&ui);
    assert_eq!(t.last().map(String::as_str), Some("Second answer."));
    assert!(t.contains(&"List the backups. Done".to_owned()));
    // The second turn carries the first one's history.
    assert!(mock.requests()[3].input().len() > mock.requests()[0].input().len());
}

// ---- a change the model asks for ---------------------------------------------------------------

#[test]
fn a_request_waits_for_a_click_then_shows_tidys_own_lines_and_sends_nothing() {
    let (mut ui, _mock) = chat(asks_for_a_move(), true);
    let before = ui.phone.page_ids();
    say(&mut ui, "Move my first icon down page 1");
    idle(&mut ui);
    ui.frames(10);

    // The model's whole job ended in a request. Nothing reached the phone.
    assert_eq!(ui.phone.sends(), 0);
    assert_eq!(ui.phone.page_ids(), before);
    let id = request_id(&ui);
    assert_eq!(state_of(&ui, &id), RequestState::Pending);

    // The model does not pick the moment: the sheet stays closed, and a card waits for a click.
    assert!(matches!(ui.rt.state.sheet(), Sheet::Closed));
    assert!(ui.has("chat-waiting"));
    open_request(&mut ui);

    // The request is on the sheet, with the lines of tidy's plan.
    let Sheet::Request(r) = ui.rt.state.sheet() else {
        panic!("the request should be on the sheet");
    };
    assert_eq!(r.request, id);
    assert!(!r.changes.is_empty());
    let queued = ui
        .rt
        .state
        .assistant()
        .and_then(|a| a.request(&id))
        .expect("the request")
        .proposal
        .changes;
    assert_eq!(r.changes, queued, "the sheet shows the plan's own lines");
    for (i, line) in queued.iter().enumerate() {
        let e = ui
            .element(&format!("request-change-{i}"))
            .unwrap_or_else(|| panic!("line {i} is on the sheet"));
        assert_eq!(e.label.as_deref(), Some(line.as_str()));
    }
    assert!(ui.has("request-approve") && ui.has("request-deny"));
    // The chat shows the request as waiting for the person.
    assert!(ui.has(&format!("chat-request-{}", request_row(&ui))));
    assert_eq!(
        ui.element(&format!("chat-request-{}-state", request_row(&ui)))
            .and_then(|e| e.label),
        Some("Waiting for you".to_owned())
    );
    assert!(ui.has(&format!("chat-request-{}-review", request_row(&ui))));
}

#[test]
fn approving_a_request_writes_the_move_to_the_demo_phone() {
    let (mut ui, _mock) = chat(asks_for_a_move(), true);
    let before = ui.phone.page_ids();
    say(&mut ui, "Move my first icon down page 1");
    idle(&mut ui);
    ui.frames(10);
    let id = request_id(&ui);
    open_request(&mut ui);
    let Sheet::Request(r) = ui.rt.state.sheet() else {
        panic!("the request should be on the sheet");
    };
    let planned = r.changes.clone();

    // Only this click sends.
    ui.until_armed();
    ui.click("request-approve");
    ui.wait("the write ends", |t| matches!(t.sheet(), Sheet::Done(_)));
    ui.frames(10);

    assert_eq!(ui.phone.sends(), 1, "one write, through the runner");
    let after = ui.phone.page_ids();
    assert_ne!(after, before, "the Demo phone shows the move");
    let mut a = after[0].clone();
    let mut b = before[0].clone();
    a.sort();
    b.sort();
    assert_eq!(a, b, "the same icons, in another order");
    assert_eq!(after[1..], before[1..], "no other page moved");

    let Sheet::Done(f) = ui.rt.state.sheet() else {
        panic!("the result");
    };
    assert_eq!(f.verdict, Verdict::Verified, "{}: {}", f.title, f.detail);
    assert_eq!(
        f.sent, planned,
        "the lines the approval planned are the ones shown"
    );
    assert!(f.backup.is_some(), "a backup was saved before the write");
    assert!(ui.has("sent-0"));
    assert_eq!(
        state_of(&ui, &id),
        RequestState::Done {
            outcome: "verified".to_owned()
        }
    );

    // The editor shows what the phone holds now, and has no edits of its own.
    assert!(ui.rt.state.lines().is_empty());
    assert_eq!(ui.rt.state.base(), ui.rt.state.draft());
    ui.click("done");
    assert!(!ui.has("sheet"));
    // The chat's request card says what came of it.
    assert_eq!(
        ui.element(&format!("chat-request-{}-state", request_row(&ui)))
            .and_then(|e| e.label),
        Some("Applied".to_owned())
    );
    assert!(!ui.has(&format!("chat-request-{}-review", request_row(&ui))));
}

#[test]
fn denying_a_request_sends_nothing_and_closes_it() {
    let (mut ui, _mock) = chat(asks_for_a_move(), true);
    let before = ui.phone.page_ids();
    say(&mut ui, "Move my first icon");
    idle(&mut ui);
    ui.frames(10);
    let id = request_id(&ui);
    open_request(&mut ui);
    ui.click("request-deny");
    ui.wait("the denial", |t| {
        t.assistant()
            .and_then(|a| a.request(&id))
            .is_some_and(|v| v.state == RequestState::Denied)
    });
    ui.frames(3);
    assert!(matches!(ui.rt.state.sheet(), Sheet::Closed));
    assert_eq!(ui.phone.sends(), 0);
    assert_eq!(ui.phone.page_ids(), before);
    assert!(
        !ui.has(&format!("chat-request-{}-review", request_row(&ui))),
        "a denied request cannot be reviewed"
    );
    assert!(!ui.has("chat-waiting"));
}

#[test]
fn a_request_closed_without_an_answer_stays_pending_and_can_be_reopened() {
    let (mut ui, _mock) = chat(asks_for_a_move(), true);
    say(&mut ui, "Move my first icon");
    idle(&mut ui);
    ui.frames(10);
    let id = request_id(&ui);
    open_request(&mut ui);
    ui.escape();
    assert!(
        matches!(ui.rt.state.sheet(), Sheet::Closed),
        "Escape closes the sheet"
    );
    assert_eq!(state_of(&ui, &id), RequestState::Pending);
    assert_eq!(ui.phone.sends(), 0);
    let review = format!("chat-request-{}-review", request_row(&ui));
    ui.click(&review);
    assert!(matches!(ui.rt.state.sheet(), Sheet::Request(_)));
}

#[test]
fn a_phone_that_changed_since_the_plan_refuses_the_approval() {
    let (mut ui, _mock) = chat(asks_for_a_move(), true);
    say(&mut ui, "Move my first icon");
    idle(&mut ui);
    ui.frames(10);
    let id = request_id(&ui);
    open_request(&mut ui);
    // Someone moves an icon on the phone while the sheet is open.
    ui.phone.edit(common::swap_first_two);
    let moved = ui.phone.page_ids();
    ui.until_armed();
    ui.click("request-approve");
    ui.wait("the answer", |t| matches!(t.sheet(), Sheet::Done(_)));
    ui.frames(5);
    assert_eq!(ui.phone.sends(), 0, "nothing was sent");
    assert_eq!(ui.phone.page_ids(), moved);
    let Sheet::Done(f) = ui.rt.state.sheet() else {
        panic!("the answer");
    };
    assert_eq!(f.verdict, Verdict::Stopped);
    assert_eq!(
        f.title,
        "The phone changed since the assistant planned this"
    );
    assert_eq!(state_of(&ui, &id), RequestState::Stale);
    // The editor read the phone again: it shows what the phone holds.
    assert_eq!(ui.rt.state.base(), ui.rt.state.draft());
}

#[test]
fn a_press_on_approve_before_the_buttons_are_seen_is_ignored() {
    let (mut ui, _mock) = chat(asks_for_a_move(), true);
    say(&mut ui, "Move my first icon");
    ui.wait("the request", |t| t.next_request().is_some());
    // The frame the sheet opens on: its buttons have not been on screen yet. The guard of Apply
    // holds Approve too.
    ui.rt.update(|t, _| t.review_next_request());
    assert!(matches!(ui.rt.state.sheet(), Sheet::Request(_)));
    assert!(!ui.rt.state.send_armed());
    ui.rt.update(|t, _| t.approve_request());
    ui.frames(3);
    assert!(matches!(ui.rt.state.sheet(), Sheet::Request(_)));
    assert_eq!(ui.phone.sends(), 0);
    // A moment later the same press goes through.
    ui.until_armed();
    ui.rt.update(|t, _| t.approve_request());
    ui.wait("the write ends", |t| matches!(t.sheet(), Sheet::Done(_)));
    assert_eq!(ui.phone.sends(), 1);
}

#[test]
fn a_request_waits_while_the_sheet_is_busy_and_opens_on_a_click_after() {
    let (mut ui, _mock) = chat(asks_for_a_move(), true);
    // The person is reviewing their own edits when the model's request comes in.
    ui.edit(tidy_app::scenes::edited);
    ui.edit(Tidy::review);
    assert!(matches!(ui.rt.state.sheet(), Sheet::Review(_)));
    ui.edit(|t| {
        t.chat_input_mut().replace_text("Move my first icon");
        t.chat_send();
    });
    idle(&mut ui);
    ui.frames(10);
    assert!(
        matches!(ui.rt.state.sheet(), Sheet::Review(_)),
        "the person's own sheet stays"
    );
    assert!(
        !panel(&ui.rt.state).requests().is_empty(),
        "the request is filed"
    );
    ui.rt.update(|t, _| t.review_next_request());
    assert!(
        matches!(ui.rt.state.sheet(), Sheet::Review(_)),
        "Review… waits while the sheet is busy"
    );
    ui.click("cancel");
    ui.frames(5);
    assert!(
        matches!(ui.rt.state.sheet(), Sheet::Closed),
        "the request does not open by itself"
    );
    open_request(&mut ui);
    assert_eq!(ui.phone.sends(), 0);
}

/// The first icon of page 3 moved to the third place: an edit away from what the model moves.
fn reorder_page_three(t: &mut Tidy) {
    let page = &t.draft().pages()[2];
    let key = page.key();
    let first = page
        .tiles()
        .iter()
        .find_map(|x| match x {
            tidy_core::Tile::Icon(i) => Some(i.id().clone()),
            _ => None,
        })
        .expect("an icon on page 3");
    t.edit(|s| {
        let _ = s.move_item(
            &first,
            tidy_core::Place {
                container: tidy_core::Container::Page(key),
                index: 2,
            },
        );
    });
}

#[test]
fn the_editors_own_edits_survive_the_approval_of_a_request() {
    let (mut ui, _mock) = chat(asks_for_a_move(), true);
    ui.edit(reorder_page_three);
    assert_eq!(ui.rt.state.lines().len(), 1);
    let own = ui.rt.state.lines()[0].text.clone();
    say(&mut ui, "Move my first icon");
    idle(&mut ui);
    ui.frames(10);
    open_request(&mut ui);
    ui.until_armed();
    ui.click("request-approve");
    ui.wait("the write ends", |t| matches!(t.sheet(), Sheet::Done(_)));
    assert_eq!(ui.phone.sends(), 1);
    // The write was the model's request, not the draft: the draft still holds the person's edit
    // on top of what the phone holds now.
    assert_eq!(ui.rt.state.lines().len(), 1);
    assert_eq!(ui.rt.state.lines()[0].text, own);
}

// ---- a request waits for the person ----------------------------------------------------------

/// The probe of the review: a request comes in while the person writes their next message. Had
/// the sheet opened by itself, as a modal with Approve as its default button, the Return meant
/// for the chat would have approved it.
#[test]
fn a_request_that_comes_while_the_person_types_takes_no_key() {
    let mut steps = asks_for_a_move();
    steps.push(answer("Noted."));
    let (mut ui, mock) = chat(steps, true);
    say(&mut ui, "Move my first icon");
    type_text(&mut ui, "and the second one");
    ui.wait("the request", |t| t.next_request().is_some());
    idle(&mut ui);
    // Well past the guard of a sheet's buttons.
    ui.frames(60);
    assert!(matches!(ui.rt.state.sheet(), Sheet::Closed));
    enter(&mut ui);
    idle(&mut ui);
    assert_eq!(ui.phone.sends(), 0, "Return approved nothing");
    assert!(matches!(ui.rt.state.sheet(), Sheet::Closed));
    // Return went where the person typed: to the chat.
    assert_eq!(mock.requests().len(), 5);
    assert_eq!(
        transcript(&ui).last().map(String::as_str),
        Some("Noted."),
        "{:?}",
        transcript(&ui)
    );
    let id = request_id(&ui);
    assert_eq!(state_of(&ui, &id), RequestState::Pending);

    // On the sheet too, Return approves nothing: there is no default button.
    open_request(&mut ui);
    ui.until_armed();
    enter(&mut ui);
    ui.frames(30);
    assert!(matches!(ui.rt.state.sheet(), Sheet::Request(_)));
    assert_eq!(ui.phone.sends(), 0);
    assert_eq!(state_of(&ui, &id), RequestState::Pending);
    // Only a click does.
    ui.click("request-approve");
    ui.wait("the write ends", |t| matches!(t.sheet(), Sheet::Done(_)));
    assert_eq!(ui.phone.sends(), 1);
}

/// The person tries every way to the request while it is held: the card's button, the panel's
/// card and the call itself.
fn try_to_open(ui: &mut Ui, id: &tidy_engine::tools::RequestId) {
    assert!(!ui.rt.state.can_open_request());
    ui.click("chat-waiting-review");
    ui.click(&format!("chat-request-{}-review", request_row(ui)));
    let id = id.clone();
    ui.rt.update(move |t, _| t.review_request(&id));
    ui.frames(3);
    assert!(
        !matches!(ui.rt.state.sheet(), Sheet::Request(_)),
        "the request stays held"
    );
}

#[test]
fn a_restore_offer_holds_a_request_until_the_person_decides_it() {
    let mut ui = common::needs_attention();
    // The offer outlives its sheet.
    ui.escape();
    assert!(matches!(ui.rt.state.sheet(), Sheet::Closed));
    assert!(ui.rt.state.can_restore());
    let (mut ui, _mock) = chat_on(ui, asks_for_a_move(), true);
    say(&mut ui, "Move my first icon");
    idle(&mut ui);
    ui.frames(10);
    let id = request_id(&ui);
    assert!(ui.has("chat-waiting"));
    assert!(
        ui.rt
            .state
            .request_held()
            .is_some_and(|w| w.contains("Restore offer")),
        "the card says what holds the request"
    );
    try_to_open(&mut ui, &id);
    assert_eq!(ui.phone.sends(), 1, "only the editor's own write");
    assert!(ui.rt.state.can_restore(), "the offer still waits");
    assert_eq!(state_of(&ui, &id), RequestState::Pending);

    // The person decides the offer: Keep. Now the request opens, and Approve runs.
    ui.edit(Tidy::show_restore);
    ui.click("keep-current");
    assert!(!ui.rt.state.can_restore());
    open_request(&mut ui);
    ui.until_armed();
    ui.click("request-approve");
    ui.wait("the approval ends", |t| matches!(t.sheet(), Sheet::Done(_)));
    assert_ne!(
        state_of(&ui, &id),
        RequestState::Pending,
        "the request was decided"
    );
}

#[test]
fn a_write_that_needs_check_phone_holds_a_request() {
    let (mut ui, _mock) = chat(asks_for_a_move(), true);
    say(&mut ui, "Move my first icon");
    idle(&mut ui);
    ui.frames(10);
    let id = request_id(&ui);
    assert!(ui.rt.state.can_open_request());
    // The person applies their own edits; the read after the write fails, so its journal stays
    // open and tidy does not know what the phone shows.
    ui.edit(tidy_app::scenes::edited);
    ui.phone.interfere_after_send(common::reverse_first_page);
    ui.phone.fail_read_after_send(2);
    ui.click("review");
    ui.click("apply");
    ui.wait("the apply ends", |t| matches!(t.sheet(), Sheet::Done(_)));
    assert!(ui.rt.state.needs_check());
    ui.escape();
    assert!(
        ui.rt
            .state
            .request_held()
            .is_some_and(|w| w.contains("Check the phone")),
    );
    try_to_open(&mut ui, &id);
    assert_eq!(ui.phone.sends(), 1);
    assert!(ui.rt.state.needs_check(), "the check still waits");

    // Check Phone closes the write and makes the Restore offer: that holds the request too.
    ui.edit(Tidy::check_phone);
    ui.wait("the check ends", |t| matches!(t.sheet(), Sheet::Done(_)));
    assert!(!ui.rt.state.needs_check());
    assert!(ui.rt.state.can_restore());
    ui.escape();
    try_to_open(&mut ui, &id);
    ui.edit(Tidy::show_restore);
    ui.click("keep-current");
    open_request(&mut ui);
    assert_eq!(ui.phone.sends(), 1);
}

/// A model that plans two moves and asks for the first, the second, and the first again.
fn asks_twice_and_repeats() -> Vec<Step> {
    vec![
        calls(vec![("c1", "read_layout", json!({}))]),
        step(|seen| {
            let layout = seen.output_of("c1").expect("the layout");
            let item = layout["pages"][0]["items"][0]["id"].clone();
            let plan = |position: u32| {
                json!({
                    "base": layout["base"],
                    "ops": [{"op": "move", "item": item, "to": {"at": "page", "page": 1, "position": position}}]
                })
            };
            sse(&call_events(&[
                ("c2", "propose", plan(3)),
                ("c3", "propose", plan(4)),
            ]))
        }),
        step(|seen| {
            let a = seen.output_of("c2").expect("the first proposal");
            let b = seen.output_of("c3").expect("the second proposal");
            sse(&call_events(&[
                ("c4", "request_apply", json!({"proposal": a["proposal"]})),
                ("c5", "request_apply", json!({"proposal": b["proposal"]})),
                ("c6", "request_apply", json!({"proposal": a["proposal"]})),
            ]))
        }),
        answer("Two changes wait for you."),
    ]
}

#[test]
fn requests_wait_in_the_order_they_came_and_a_repeated_ask_waits_once() {
    let (mut ui, _mock) = chat(asks_twice_and_repeats(), true);
    say(&mut ui, "Move my first icon");
    idle(&mut ui);
    ui.frames(10);
    let filed = panel(&ui.rt.state).requests().to_vec();
    assert_eq!(filed.len(), 2, "the repeated ask is the same request");
    assert_ne!(filed[0], filed[1]);
    let waiting: Vec<_> = panel(&ui.rt.state).unshown().cloned().collect();
    assert_eq!(waiting, filed, "oldest first");
    assert_eq!(ui.rt.state.next_request().as_ref(), Some(&filed[0]));

    open_request(&mut ui);
    let Sheet::Request(r) = ui.rt.state.sheet() else {
        panic!("the request");
    };
    assert_eq!(r.request, filed[0], "the oldest opens first");
    ui.escape();
    assert_eq!(ui.rt.state.next_request().as_ref(), Some(&filed[1]));
    open_request(&mut ui);
    let Sheet::Request(r) = ui.rt.state.sheet() else {
        panic!("the request");
    };
    assert_eq!(r.request, filed[1]);
    ui.escape();
    assert!(ui.rt.state.next_request().is_none());
    assert!(!ui.has("chat-waiting"));
    assert_eq!(ui.phone.sends(), 0);
}

// ---- sign-out and errors ---------------------------------------------------------------------

#[test]
fn signing_out_mid_turn_forgets_the_conversation_and_drops_the_turns_last_words() {
    let (mut ui, mock) = chat(
        vec![
            answer("hello"),
            // The second answer is slow: the person signs out while it runs.
            step(|_| sse(&text_events(&["too late"])).set_delay(std::time::Duration::from_secs(3))),
            answer("fresh"),
        ],
        true,
    );
    say(&mut ui, "first");
    idle(&mut ui);
    say(&mut ui, "second");
    ui.wait("the second turn reaches the model", |_| {
        mock.requests().len() == 2
    });
    assert!(panel(&ui.rt.state).busy());
    ui.click("chat-sign-out");
    ui.wait("signed out", |t| account(t) == Account::SignedOut);
    ui.frames(30);
    assert!(
        panel(&ui.rt.state).messages().is_empty(),
        "no late notice of the stopped turn: {:?}",
        transcript(&ui)
    );
    assert!(!panel(&ui.rt.state).busy());

    // Sign in again: the next turn starts from nothing.
    ui.click("chat-sign-in");
    ui.wait("the sign-in page", |t| panel(t).sign_in_url().is_some());
    let opened = ui.rt.take_url_requests();
    let page = &opened[0];
    let redirect = mock::param(page, "redirect_uri").expect("a redirect address");
    let state = mock::param(page, "state").expect("a state");
    let status = mock::browse(&format!("{redirect}?code=made-up-code&state={state}"));
    assert!(status.contains("200"), "{status}");
    ui.wait("signed in", |t| matches!(account(t), Account::SignedIn(_)));
    say(&mut ui, "third");
    idle(&mut ui);
    assert_eq!(transcript(&ui), ["third".to_owned(), "fresh".to_owned()]);
    let seen = mock.requests();
    assert_eq!(seen.len(), 3);
    let said: Vec<&serde_json::Value> = seen[2]
        .input()
        .iter()
        .filter_map(|i| {
            i["content"][0]["text"]
                .as_str()
                .map(|_| &i["content"][0]["text"])
        })
        .collect();
    assert!(
        !said.iter().any(|t| *t == "first" || *t == "hello"),
        "the old conversation reached the model: {said:?}"
    );
}

#[test]
fn a_model_the_service_does_not_have_names_tidy_model() {
    let (mut ui, _mock) = chat(
        vec![step(|_| {
            wiremock::ResponseTemplate::new(404).set_body_string("{}")
        })],
        true,
    );
    say(&mut ui, "hello");
    idle(&mut ui);
    ui.frames(3);
    let last = transcript(&ui).pop().expect("a notice");
    assert!(last.contains("TIDY_MODEL"), "{last}");
}

/// The chat's `ModelTools` reads the person's marks: the turn carries them, and the model's own
/// `annotations` call returns them.
#[test]
fn the_model_reads_the_persons_marks() {
    let mut ui = Ui::new();
    ui.click("tool-mark");
    let at = ui.center_of("Notes 2");
    ui.rt.pointer_down(at[0], at[1]);
    ui.rt.frame(0.0);
    ui.rt.pointer_up(at[0], at[1]);
    ui.frames(3);
    assert_eq!(ui.rt.state.marks().user_count(), 1, "a mark on Notes 2");
    let (mut ui, mock) = chat_on(
        ui,
        vec![
            calls(vec![("c1", "annotations", json!({}))]),
            answer("You marked one app."),
        ],
        true,
    );
    say(&mut ui, "What did I mark?");
    idle(&mut ui);
    let seen = mock.requests();
    let first = seen.first().expect("a request");
    let carried = first.input().iter().any(|i| {
        i["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("The user's marks") && t.contains("\"m1\""))
    });
    assert!(carried, "the turn carries the marks: {:?}", first.input());
    let out = seen
        .iter()
        .find_map(|s| s.output_of("c1"))
        .expect("the tool's output");
    let marks = out["marks"].as_array().expect("marks");
    assert_eq!(marks.len(), 1, "{out}");
    assert_eq!(marks[0]["layer"], "user");
}
