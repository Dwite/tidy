//! Renders the assistant's panel in its key states to PNG, on the headless GPU, into
//! `artifacts/` (or the folder `TIDY_SHOTS` names), beside the editor's shots of `render.rs`. The
//! element-tree tests in `chat.rs` are the checks; these pictures are the secondary evidence, and
//! CI uploads them. Nothing here is committed.
//!
//! The model is a local mock. Every shot is the real panel on the real chat thread, except the
//! ones of a failed sign-in and of a chat that could not start, which feed the panel what the
//! thread would report.

mod common;
mod mock;

use std::path::PathBuf;

use common::Ui;
use mock::{Hold, Mocked, answer, call_events, calls, sse, step};
use rune::render::{Gpu, Offscreen, Renderer, write_png};
use rune::{Key, KeyEvent, Mods};
use serde_json::json;
use tidy_app::chat::{Account, LinkEvent};
use tidy_app::demo::DemoPhone;
use tidy_app::sheet::Sheet;
use tidy_app::state::Tidy;
use tidy_app::view::{MIN_WINDOW, WINDOW};
use tidy_chat::AuthError;

const SCALE: f32 = 2.0;

fn out_dir() -> PathBuf {
    let dir = std::env::var_os("TIDY_SHOTS").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../artifacts"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&dir).expect("create the shots folder");
    dir.canonicalize().expect("the shots folder path")
}

struct Camera {
    gpu: Gpu,
    renderer: Renderer,
    dir: PathBuf,
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "window sizes are small positive point counts"
)]
fn pixels(points: f32) -> u32 {
    (points * SCALE).round() as u32
}

impl Camera {
    fn new() -> Self {
        let gpu = Gpu::headless();
        let renderer = Renderer::new(&gpu.device, rune::render::OFFSCREEN_FORMAT);
        Self {
            gpu,
            renderer,
            dir: out_dir(),
        }
    }

    fn shoot(&mut self, ui: &mut Ui, name: &str) {
        let (w, h) = (pixels(ui.size.0), pixels(ui.size.1));
        let target = Offscreen::new(&self.gpu.device, w, h);
        ui.rt.frame(0.0);
        self.renderer.render_runtime_to_offscreen(
            &self.gpu.device,
            &self.gpu.queue,
            &target,
            &mut ui.rt,
        );
        let rgba = target.read(&self.gpu.device);
        assert_eq!(rgba.len(), usize::try_from(w * h * 4).expect("pixel count"));
        assert!(
            rgba.chunks(4).any(|p| p[..3] != rgba[..3]),
            "{name} is not one flat colour"
        );
        write_png(&self.dir.join(format!("{name}.png")), w, h, &rgba).expect("write the png");
    }
}

fn account(t: &Tidy) -> Account {
    t.assistant().expect("the chat is on").panel().account()
}

fn panel_busy(t: &Tidy) -> bool {
    t.assistant().expect("the chat is on").panel().busy()
}

/// A window on the Demo phone with the chat panel open.
fn window(setup: impl FnOnce() -> tidy_app::chat::ChatSetup, dark: bool) -> Ui {
    let mut ui = Ui::scaled(DemoPhone::new(), dark, SCALE);
    ui.edit(|t| {
        t.enable_chat(setup());
        t.toggle_chat();
    });
    ui.wait("the sign-in check", |t| account(t) != Account::Checking);
    ui.settle();
    ui
}

fn say(ui: &mut Ui, text: &str) {
    ui.click("chat-input");
    ui.rt.key(KeyEvent {
        key: Key::Text(text.to_owned()),
        mods: Mods::default(),
    });
    ui.frames(3);
    ui.click("chat-send");
}

fn asks_for_a_move() -> Vec<mock::Step> {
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

#[test]
fn the_panel_renders_in_its_key_states() {
    let mut cam = Camera::new();

    for (dark, theme) in [(false, "light"), (true, "dark")] {
        // Signed out.
        let mock = Mocked::new(vec![]);
        let mut ui = window(|| mock.signed_out(), dark);
        assert!(ui.has("chat-signed-out"));
        cam.shoot(&mut ui, &format!("chat-signed-out-{theme}"));

        // Waiting for the browser.
        ui.click("chat-sign-in");
        ui.wait("the sign-in page", |t| {
            t.assistant()
                .is_some_and(|a| a.panel().sign_in_url().is_some())
        });
        ui.settle();
        assert!(ui.has("chat-signing-in"));
        cam.shoot(&mut ui, &format!("chat-signing-in-{theme}"));

        // The sign-in failed.
        ui.edit(|t| {
            t.assistant_mut()
                .expect("the chat is on")
                .panel_mut()
                .apply(LinkEvent::SignInFailed(AuthError::Denied));
        });
        ui.settle();
        assert!(ui.has("chat-sign-in-failed"));
        cam.shoot(&mut ui, &format!("chat-sign-in-failed-{theme}"));

        // Streaming: the first words of an answer, the rest held back.
        let hold = Hold::start(
            &["Your first page has ", "a Work folder, "],
            &["and nine apps."],
        );
        let mock = Mocked::new(vec![]);
        let mut ui = window(|| mock.signed_in_at(&hold.base), dark);
        assert!(ui.has("chat-empty"));
        cam.shoot(&mut ui, &format!("chat-empty-{theme}"));
        say(&mut ui, "What is on my first page?");
        ui.wait("the first words", |t| {
            t.assistant().is_some_and(|a| {
                a.panel()
                    .messages()
                    .iter()
                    .any(|m| matches!(m, tidy_app::chat::Message::Assistant(_)))
            })
        });
        ui.settle();
        assert!(ui.has("chat-stop"));
        cam.shoot(&mut ui, &format!("chat-streaming-{theme}"));
        hold.release();
        ui.wait("the answer ends", |t| !panel_busy(t));
        ui.settle();
        cam.shoot(&mut ui, &format!("chat-answer-{theme}"));

        // A tool call the model made, and a request waiting for the person: a card, not the
        // sheet. The sheet opens on a click of Review….
        let mock = Mocked::new(asks_for_a_move());
        let mut ui = window(|| mock.signed_in(), dark);
        say(&mut ui, "Move my first icon a little way down page 1");
        ui.wait("the turn ends", |t| !panel_busy(t));
        ui.settle();
        assert!(matches!(ui.rt.state.sheet(), Sheet::Closed));
        assert!(ui.has("chat-waiting-review"));
        cam.shoot(&mut ui, &format!("chat-review-card-{theme}"));
        ui.click("chat-waiting-review");
        ui.settle();
        assert!(matches!(ui.rt.state.sheet(), Sheet::Request(_)));
        cam.shoot(&mut ui, &format!("chat-request-sheet-{theme}"));
        // Behind the sheet: the conversation, with its tool rows and the request.
        ui.escape();
        ui.settle();
        assert!(ui.has("chat-request-3"));
        cam.shoot(&mut ui, &format!("chat-tool-calls-{theme}"));

        // After the click: the write, and its result with the lines tidy sent.
        ui.click("chat-request-3-review");
        ui.settle();
        ui.until_armed();
        ui.click("request-approve");
        ui.wait("the write ends", |t| matches!(t.sheet(), Sheet::Done(_)));
        ui.settle();
        cam.shoot(&mut ui, &format!("chat-request-result-{theme}"));
    }
}

#[test]
fn the_panel_renders_its_errors_and_held_requests() {
    let mut cam = Camera::new();

    for (dark, theme) in [(false, "light"), (true, "dark")] {
        // The chat could not start.
        let mock = Mocked::new(vec![]);
        let mut ui = window(|| mock.signed_out(), dark);
        ui.edit(|t| {
            t.assistant_mut()
                .expect("the chat is on")
                .panel_mut()
                .apply(LinkEvent::Unavailable);
        });
        ui.settle();
        assert!(ui.has("chat-unavailable"));
        cam.shoot(&mut ui, &format!("chat-unavailable-{theme}"));

        // Stopped mid-answer.
        let hold = Hold::start(&["Let me look at "], &["your pages."]);
        let mock = Mocked::new(vec![]);
        let mut ui = window(|| mock.signed_in_at(&hold.base), dark);
        say(&mut ui, "What is on my first page?");
        ui.wait("the first words", |t| {
            t.assistant().is_some_and(|a| {
                a.panel()
                    .messages()
                    .iter()
                    .any(|m| matches!(m, tidy_app::chat::Message::Assistant(_)))
            })
        });
        ui.click("chat-stop");
        ui.wait("the turn ends", |t| !panel_busy(t));
        ui.settle();
        assert!(ui.has("chat-notice-2"));
        cam.shoot(&mut ui, &format!("chat-stopped-{theme}"));

        // The service answered with an error: tidy's words, not the service's.
        let mock = Mocked::new(vec![step(|_| {
            wiremock::ResponseTemplate::new(403).set_body_string("secret server text")
        })]);
        let mut ui = window(|| mock.signed_in(), dark);
        say(&mut ui, "Tidy my first page");
        ui.wait("the turn ends", |t| !panel_busy(t));
        ui.settle();
        assert!(ui.has("chat-notice-1"));
        cam.shoot(&mut ui, &format!("chat-service-error-{theme}"));

        // A request the phone changed under: refused, nothing sent, and the card says so.
        let mock = Mocked::new(asks_for_a_move());
        let mut ui = window(|| mock.signed_in(), dark);
        say(&mut ui, "Move my first icon a little way down page 1");
        ui.wait("the turn ends", |t| !panel_busy(t));
        ui.click("chat-waiting-review");
        ui.phone.edit(common::swap_first_two);
        ui.until_armed();
        ui.click("request-approve");
        ui.wait("the answer", |t| matches!(t.sheet(), Sheet::Done(_)));
        ui.settle();
        cam.shoot(&mut ui, &format!("chat-request-refused-sheet-{theme}"));
        ui.click("done");
        ui.settle();
        assert_eq!(ui.phone.sends(), 0);
        cam.shoot(&mut ui, &format!("chat-request-refused-{theme}"));

        // A request held by a Restore offer: the card says why, and Review… waits.
        let mut ui = common::needs_attention_on(dark, SCALE);
        ui.escape();
        let mock = Mocked::new(asks_for_a_move());
        ui.edit(|t| {
            t.enable_chat(mock.signed_in());
            t.toggle_chat();
        });
        ui.wait("signed in", |t| account(t) != Account::Checking);
        say(&mut ui, "Move my first icon a little way down page 1");
        ui.wait("the turn ends", |t| !panel_busy(t));
        ui.settle();
        assert!(ui.rt.state.request_held().is_some());
        cam.shoot(&mut ui, &format!("chat-review-held-{theme}"));
    }
}

#[test]
fn the_panel_fits_the_smallest_window() {
    let mut cam = Camera::new();
    let mock = Mocked::new(asks_for_a_move());
    let mut ui = Ui::sized(
        DemoPhone::new(),
        false,
        SCALE,
        common::instant(),
        MIN_WINDOW,
    );
    ui.edit(|t| {
        t.enable_chat(mock.signed_in());
        t.toggle_chat();
    });
    ui.wait("signed in", |t| account(t) != Account::Checking);
    say(&mut ui, "Move my first icon");
    ui.wait("the turn ends", |t| !panel_busy(t));
    ui.escape();
    ui.settle();
    // The phone, the panel and the composer all show whole in the smallest window.
    assert!(ui.fully_visible("chat-panel"), "the panel");
    assert!(ui.fully_visible("chat-input"), "the box to write in");
    assert!(ui.fully_visible("chat-send"), "Send");
    assert!(ui.has("phone"), "the phone still shows");
    cam.shoot(&mut ui, "chat-min-window-light");
    let _ = WINDOW;
}
