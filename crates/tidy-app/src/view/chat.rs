//! The assistant's panel: the ChatGPT sign-in, the conversation, and the box to write in.
//!
//! It takes the place of the change list at the right of the canvas. Messages from the model are
//! the model's words in their own bubble. Everything else is tidy's: the tool rows, the request
//! lines (written from tidy's plan) and the state of a request. A change request is never
//! decided here: its row opens the approval sheet, where only the person's click approves.

use rune::{Align, El, LoopSpec, ScrollSpec, col, el, row, text, text_input};
use tidy_engine::tools::{RequestId, RequestState};

use super::controls::{Look, button, icon_button, pill, rule};
use super::glyphs::{self, glyph};
use super::theme::{Theme, ty};
use crate::chat::{Account, ChatPanel, Message, Notice, ToolRow, ToolStatus, sign_in_failure};
use crate::state::Tidy;

/// The panel is a little wider than the change list: a message needs the room.
pub const WIDTH: f32 = 328.0;

const CHAT: &[&str] = &["M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"];
const SEND: &[&str] = &["M12 19V5", "m5 12 7-7 7 7"];
const STOP: &[&str] = &["M7 7h10v10H7z"];
const SIGN_OUT: &[&str] = &[
    "M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4",
    "m16 17 5-5-5-5",
    "M21 12H9",
];

/// The toolbar's button for the panel: it lights while the panel shows, and while a request of
/// the assistant waits for the person.
#[must_use]
pub fn toolbar_button(t: &Theme, tidy: &Tidy) -> El {
    let waits = tidy.next_request().is_some();
    let b = icon_button(
        t,
        "chat-toggle",
        if waits {
            "Assistant: a change waits for you"
        } else {
            "Assistant"
        },
        CHAT,
        true,
        |app: &mut Tidy, _| app.toggle_chat(),
    );
    if tidy.chat_open() || waits {
        b.fill(t.accent_soft)
    } else {
        b
    }
}

fn header(t: &Theme, tidy: &Tidy, panel: &ChatPanel) -> El {
    let mut actions = row().gap(2.0).items_center();
    if matches!(panel.account(), Account::SignedIn(_)) {
        actions = actions
            .child(icon_button(
                t,
                "chat-new",
                "New Chat",
                glyphs::PLUS,
                !panel.busy() && !panel.messages().is_empty(),
                |app: &mut Tidy, _| app.chat_new(),
            ))
            .child(icon_button(
                t,
                "chat-sign-out",
                "Sign Out of ChatGPT",
                SIGN_OUT,
                true,
                |app: &mut Tidy, _| app.chat_sign_out(),
            ));
    }
    let _ = tidy;
    row()
        .h(48.0)
        .w_full()
        .px(14.0)
        .items_center()
        .justify_between()
        .child(text("Assistant").font(ty::TITLE).color(t.text))
        .child(actions)
}

/// A card in the middle of the panel: a glyph, a title, words and the buttons.
fn card(t: &Theme, key: &str, icon: &[&str], title: &str, words: &str, buttons: Vec<El>) -> El {
    let mut c = col()
        .key(key.to_owned())
        .w_full()
        .grow(1.0)
        .center()
        .gap(10.0)
        .px(28.0)
        .child(
            row()
                .size(44.0, 44.0)
                .radius(22.0)
                .fill(t.accent_soft)
                .center()
                .child(glyph(icon, 20.0, 1.6, t.accent_text)),
        )
        .child(
            text(title.to_owned())
                .font(ty::HEADLINE)
                .color(t.text)
                .align(Align::Center),
        )
        .child(
            text(words.to_owned())
                .font(ty::CALLOUT)
                .color(t.text_secondary)
                .wrap()
                .align(Align::Center)
                .w_full(),
        );
    if !buttons.is_empty() {
        let mut r = row().gap(8.0).pt(6.0);
        for b in buttons {
            r = r.child(b);
        }
        c = c.child(r);
    }
    c
}

fn sign_in_button(t: &Theme, label: &str) -> El {
    button(
        t,
        "chat-sign-in",
        label,
        Look::Primary,
        true,
        |app: &mut Tidy, _| app.chat_sign_in(),
    )
}

fn account_body(t: &Theme, tidy: &Tidy, panel: &ChatPanel) -> El {
    match panel.account() {
        Account::Checking => card(
            t,
            "chat-checking",
            CHAT,
            "Checking your sign-in",
            "",
            Vec::new(),
        ),
        Account::SignedOut => card(
            t,
            "chat-signed-out",
            CHAT,
            "Sign in to chat",
            "Sign in with ChatGPT and ask for changes in your own words. The assistant plans them. You approve every one, and only on the Demo phone.",
            vec![sign_in_button(t, "Sign in with ChatGPT")],
        ),
        Account::SigningIn => {
            let mut buttons = vec![button(
                t,
                "chat-cancel-sign-in",
                "Cancel",
                Look::Plain,
                true,
                |app: &mut Tidy, _| app.chat_cancel_sign_in(),
            )];
            if panel.sign_in_url().is_some() {
                buttons.push(button(
                    t,
                    "chat-open-again",
                    "Open Browser Again",
                    Look::Plain,
                    true,
                    |app: &mut Tidy, tx| app.chat_open_sign_in(tx),
                ));
            }
            card(
                t,
                "chat-signing-in",
                CHAT,
                "Waiting for the browser",
                "Finish the sign-in in your browser. tidy goes on from here when it is done.",
                buttons,
            )
        }
        Account::Failed(e) => card(
            t,
            "chat-sign-in-failed",
            glyphs::ALERT,
            "Not signed in",
            sign_in_failure(e),
            vec![sign_in_button(t, "Try Again")],
        ),
        Account::Unavailable => card(
            t,
            "chat-unavailable",
            glyphs::ALERT,
            "The assistant is not available",
            "tidy could not start the chat on this Mac.",
            Vec::new(),
        ),
        Account::SignedIn(_) => conversation(t, tidy, panel),
    }
}

const EXAMPLES: &str =
    "Ask for a change in your own words, such as “put the camera apps in a folder on page 2”.";

fn conversation(t: &Theme, tidy: &Tidy, panel: &ChatPanel) -> El {
    if panel.messages().is_empty() {
        return card(
            t,
            "chat-empty",
            CHAT,
            "Ask about your Home Screen",
            EXAMPLES,
            Vec::new(),
        );
    }
    let mut list = col().key("chat-list").w_full().px(12.0).py(10.0).gap(8.0);
    for (i, m) in panel.messages().iter().enumerate() {
        list = list.child(match m {
            Message::User(text) => bubble(t, i, text, true),
            Message::Assistant(text) => bubble(t, i, text, false),
            Message::Tool(r) => match &r.request {
                Some(id) => col()
                    .w_full()
                    .gap(4.0)
                    .child(tool_row(t, i, r))
                    .child(request_card(t, tidy, i, id, &r.changes)),
                None => tool_row(t, i, r),
            },
            Message::Notice(n) => notice(t, i, *n),
        });
    }
    if thinking(panel) {
        list = list.child(
            row()
                .key("chat-thinking")
                .role("status")
                .label("The assistant is working")
                .gap(8.0)
                .items_center()
                .px(4.0)
                .child(glyph(glyphs::ARC, 14.0, 2.0, t.accent).looping(LoopSpec::rotation(0.9)))
                .child(text("Working").font(ty::CALLOUT).color(t.text_secondary)),
        );
    }
    col().key("chat").w_full().grow(1.0).min_h(0.0).child(
        col()
            .key("chat-scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: true })
            .child(list),
    )
}

/// A turn runs and no text of the model shows after the last thing the person or a tool did.
fn thinking(panel: &ChatPanel) -> bool {
    panel.busy()
        && !matches!(
            panel.messages().last(),
            Some(Message::Assistant(_) | Message::Notice(_))
        )
        && !matches!(
            panel.messages().last(),
            Some(Message::Tool(ToolRow {
                status: ToolStatus::Running,
                ..
            }))
        )
}

fn bubble(t: &Theme, i: usize, words: &str, mine: bool) -> El {
    let (fill, ink) = if mine {
        (t.accent_fill, rune::Color::WHITE)
    } else {
        (t.hover, t.text)
    };
    let b = col()
        .key(format!("chat-msg-{i}"))
        .role("listitem")
        .label(words.to_owned())
        .max_w(WIDTH - 72.0)
        .px(12.0)
        .py(7.0)
        .radius(15.0)
        .continuous_corners()
        .fill(fill)
        .child(
            text(words.to_owned())
                .font(ty::BODY)
                .color(ink)
                .wrap()
                .selectable(!mine),
        );
    let r = row().w_full();
    if mine {
        r.justify_end().child(b)
    } else {
        r.child(b)
    }
}

fn notice(t: &Theme, i: usize, n: Notice) -> El {
    row()
        .key(format!("chat-notice-{i}"))
        .role("listitem")
        .label(n.text().to_owned())
        .w_full()
        .gap(6.0)
        .px(4.0)
        .items_start()
        .child(glyph(glyphs::INFO, 13.0, 1.6, t.warning).mt(1.0))
        .child(
            text(n.text().to_owned())
                .font(ty::CALLOUT)
                .color(t.text_secondary)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
}

/// What a request's state says, and the tint of its pill.
fn request_words(t: &Theme, state: &RequestState) -> (String, rune::Color) {
    match state {
        RequestState::Pending => ("Waiting for you".to_owned(), t.warning),
        RequestState::Approved { .. } => ("Approved".to_owned(), t.accent_text),
        RequestState::Applying { .. } => ("Applying".to_owned(), t.accent_text),
        RequestState::Denied => ("Denied".to_owned(), t.text_secondary),
        RequestState::Expired => ("Expired".to_owned(), t.text_secondary),
        RequestState::Stale => ("Out of date".to_owned(), t.warning),
        RequestState::Done { outcome } => match outcome.as_str() {
            "verified" => ("Applied".to_owned(), t.success),
            "already_applied" => ("Already applied".to_owned(), t.success),
            "restored" => ("Restored".to_owned(), t.warning),
            "not_applied" => ("Not applied".to_owned(), t.warning),
            _ => ("Needs a look".to_owned(), t.danger),
        },
    }
}

fn tool_row(t: &Theme, i: usize, r: &ToolRow) -> El {
    let (tint, mark) = match &r.status {
        ToolStatus::Running => (t.accent, glyphs::ARC),
        ToolStatus::Done => (t.success, glyphs::CHECK),
        ToolStatus::Refused(_) | ToolStatus::TimedOut => (t.warning, glyphs::INFO),
    };
    let mut glyph_el = glyph(mark, 13.0, 1.9, tint);
    if r.status == ToolStatus::Running {
        glyph_el = glyph_el.looping(LoopSpec::rotation(0.9));
    }
    let words = format!("{}. {}", r.asked(), r.result());
    row()
        .key(format!("chat-tool-{i}"))
        .role("listitem")
        .label(words)
        .w_full()
        .px(10.0)
        .py(7.0)
        .gap(8.0)
        .radius(9.0)
        .continuous_corners()
        .border(1.0, t.control_border)
        .items_center()
        .child(glyph_el)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(r.asked().to_owned())
                        .font(ty::CALLOUT_EMPHASIS)
                        .color(t.text)
                        .wrap(),
                )
                .child(
                    text(r.result())
                        .key(format!("chat-tool-{i}-result"))
                        .font(ty::CAPTION)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        )
}

/// The request the model filed, as its own card under its tool row: tidy's lines, its state, and
/// the way to the sheet.
fn request_card(t: &Theme, tidy: &Tidy, i: usize, id: &RequestId, changes: &[String]) -> El {
    let state = tidy
        .assistant()
        .and_then(|a| a.request(id))
        .map(|v| v.state);
    let mut lines = col().gap(4.0);
    for (n, line) in changes.iter().enumerate() {
        lines = lines.child(
            row()
                .key(format!("chat-request-{i}-line-{n}"))
                .role("listitem")
                .label(line.clone())
                .w_full()
                .gap(8.0)
                .items_start()
                .child(
                    el().size(4.0, 4.0)
                        .radius(2.0)
                        .fill(t.text_tertiary)
                        .mt(6.0),
                )
                .child(
                    text(line.clone())
                        .font(ty::CALLOUT)
                        .color(t.text_secondary)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }
    let mut head = row().w_full().gap(8.0).items_center().child(
        text("Change request")
            .font(ty::CALLOUT_EMPHASIS)
            .color(t.text)
            .grow(1.0),
    );
    let pending = state.as_ref() == Some(&RequestState::Pending);
    if let Some(state) = &state {
        let (words, tint) = request_words(t, state);
        head = head.child(
            pill(&words, tint, tint.alpha(0.16))
                .key(format!("chat-request-{i}-state"))
                .role("status")
                .label(words),
        );
    }
    let mut c = col()
        .key(format!("chat-request-{i}"))
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(10.0)
        .continuous_corners()
        .fill(t.accent_soft)
        .child(head)
        .child(lines);
    if pending {
        let id = id.clone();
        c = c.child(row().w_full().justify_end().child(button(
            t,
            &format!("chat-request-{i}-review"),
            "Review…",
            Look::Primary,
            tidy.can_open_request(),
            move |app: &mut Tidy, _| app.review_request(&id),
        )));
    }
    c
}

/// The requests that wait for the person, above the box to write in: a request never opens on
/// the sheet by itself, so this card stays in sight until the person clicks Review…. While a
/// Restore offer or a Check Phone holds it, the card says so and Review… waits.
fn waiting(t: &Theme, tidy: &Tidy, panel: &ChatPanel) -> Option<El> {
    tidy.next_request()?;
    let n = panel
        .unshown()
        .filter(|id| {
            tidy.assistant()
                .and_then(|a| a.request(id))
                .is_some_and(|v| v.state == RequestState::Pending)
        })
        .count();
    let title = if n == 1 {
        "The assistant asks you to approve a change".to_owned()
    } else {
        format!("The assistant asks you to approve {n} changes")
    };
    let words = tidy.request_held().unwrap_or(
        "Nothing is written until you approve it on the sheet. Review it when you are ready.",
    );
    Some(
        col()
            .key("chat-waiting")
            .role("status")
            .label(title.clone())
            .w_full()
            .padding(10.0)
            .gap(6.0)
            .radius(10.0)
            .continuous_corners()
            .fill(t.accent_soft)
            .child(text(title).font(ty::CALLOUT_EMPHASIS).color(t.text).wrap())
            .child(
                text(words)
                    .key("chat-waiting-words")
                    .font(ty::CALLOUT)
                    .color(t.text_secondary)
                    .wrap(),
            )
            .child(row().w_full().justify_end().child(button(
                t,
                "chat-waiting-review",
                "Review…",
                Look::Primary,
                tidy.can_open_request(),
                |app: &mut Tidy, _| app.review_next_request(),
            ))),
    )
}

fn composer(t: &Theme, panel: &ChatPanel) -> El {
    let field = text_input(panel.input(), ty::BODY)
        .key("chat-input")
        .color(t.text)
        .caret(t.accent, t.accent_soft)
        .placeholder("Ask for a change", t.text_tertiary)
        .on_edit(rune::edit_access(|app: &mut Tidy| app.chat_input_mut()))
        .on_submit(|app: &mut Tidy, _| app.chat_send());
    let field = rune::auto_grow(field, 1, 5);
    let action = if panel.busy() {
        icon_button(t, "chat-stop", "Stop", STOP, true, |app: &mut Tidy, _| {
            app.chat_stop();
        })
    } else {
        let on = panel.can_send();
        row()
            .key("chat-send")
            .role("button")
            .label("Send")
            .size(26.0, 26.0)
            .radius(13.0)
            .fill(if on { t.accent_fill } else { t.control })
            .center()
            .child(glyph(
                SEND,
                14.0,
                2.0,
                if on {
                    rune::Color::WHITE
                } else {
                    t.text_tertiary
                },
            ))
            .focusable(on)
            .disabled(!on)
            .on_press(|app: &mut Tidy| app.chat_send())
    };
    row().w_full().padding(10.0).child(
        row()
            .w_full()
            .px(12.0)
            .py(5.0)
            .gap(8.0)
            .items_end()
            .radius(18.0)
            .continuous_corners()
            .fill(t.control)
            .border(1.0, t.control_border)
            .child(field.grow(1.0).min_w(0.0))
            .child(action),
    )
}

/// The panel, in place of the change list.
#[must_use]
pub fn panel(t: &Theme, tidy: &Tidy) -> El {
    let Some(assistant) = tidy.assistant() else {
        return el();
    };
    let p = assistant.panel();
    let body = account_body(t, tidy, p);
    let mut c = col()
        .key("chat-panel")
        .w(WIDTH)
        .h_full()
        .fill(t.inspector)
        .child(header(t, tidy, p))
        .child(rule(t, false))
        .child(body);
    if matches!(p.account(), Account::SignedIn(_)) {
        if let Some(w) = waiting(t, tidy, p) {
            c = c.child(row().w_full().px(10.0).pt(10.0).child(w));
        }
        c = c.child(rule(t, false)).child(composer(t, p));
    }
    c
}
