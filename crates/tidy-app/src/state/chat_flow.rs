//! The assistant in the editor: the request sheet, and what the engine says after a click.
//!
//! This is the human side of the chat (plan PR 16). The model files a request through
//! `tidy-chat`; here the person sees it with tidy's own change lines, and a click on Approve is
//! the only way it goes on: the engine thread approves it and runs the write
//! ([`crate::engine::decide`]), and the phone is read again into the editor.

use tidy_engine::ToolError;
use tidy_engine::tools::{RequestId, RequestState};

use super::{
    Attention, Finish, Job, Latest, SENT_KEPT, Sheet, Tidy, Work, finish_from, folded_note,
    needs_check, time_text, web_clip_pages, with_web_clips,
};
use crate::chat::{Assistant, ChatSetup};
use crate::engine::{DecideJob, Decided, DenyJob, Ran, Refused, Stage};
use crate::sheet::{RequestReview, finish_not_sent, unchecked};

impl Tidy {
    /// Give the window an assistant: the chat thread starts, and the toolbar shows the button.
    /// A second call does nothing.
    pub fn enable_chat(&mut self, setup: ChatSetup) {
        if self.assistant.is_some() {
            return;
        }
        let crate::engine::Backend::Demo(phone) = &self.backend;
        let assistant = Assistant::start(phone.clone(), &self.store, setup);
        if let Some(waker) = &self.waker {
            assistant.link().set_waker(waker.clone());
        }
        self.assistant = Some(assistant);
    }

    /// The assistant, once [`Tidy::enable_chat`] gave one.
    #[must_use]
    pub fn assistant(&self) -> Option<&Assistant> {
        self.assistant.as_ref()
    }

    /// The assistant's panel state, for a test to feed it what the chat thread would report. It
    /// holds no authority: a request is decided on the sheet and by the engine thread only.
    pub fn assistant_mut(&mut self) -> Option<&mut Assistant> {
        self.assistant.as_mut()
    }

    /// Whether the chat panel shows in place of the change list.
    #[must_use]
    pub fn chat_open(&self) -> bool {
        self.assistant.as_ref().is_some_and(Assistant::open)
    }

    /// Show the chat panel, or the change list again.
    pub fn toggle_chat(&mut self) {
        if let Some(a) = &mut self.assistant {
            a.toggle();
        }
    }

    /// The person's text, from the input.
    pub fn chat_send(&mut self) {
        if let Some(a) = &mut self.assistant {
            a.send();
        }
    }

    /// The text the person is writing. A field never exists without an assistant, but a handler
    /// must still get a place to write to: a spare box then.
    pub fn chat_input_mut(&mut self) -> &mut rune::TextEdit {
        match &mut self.assistant {
            Some(a) => a.panel_mut().input_mut(),
            None => &mut self.chat_spare,
        }
    }

    /// Send the browser to the sign-in page again.
    pub fn chat_open_sign_in(&mut self, tx: &mut rune::Tx) {
        let url = self
            .assistant
            .as_ref()
            .and_then(|a| a.panel().sign_in_url());
        if let Some(url) = url {
            let _ = tx.open_url(url);
        }
    }

    pub fn chat_stop(&mut self) {
        if let Some(a) = &self.assistant {
            a.link().stop();
        }
    }

    pub fn chat_sign_in(&mut self) {
        if let Some(a) = &mut self.assistant {
            a.sign_in();
        }
    }

    pub fn chat_cancel_sign_in(&mut self) {
        if let Some(a) = &mut self.assistant {
            a.cancel_sign_in();
        }
    }

    pub fn chat_sign_out(&mut self) {
        if let Some(a) = &mut self.assistant {
            a.sign_out();
        }
    }

    pub fn chat_new(&mut self) {
        if let Some(a) = &mut self.assistant {
            a.new_chat();
        }
    }

    /// Fold the chat thread's reports in. `true` when the view must run.
    pub(super) fn poll_chat(&mut self, tx: &mut rune::Tx) -> bool {
        let Some(a) = &mut self.assistant else {
            return false;
        };
        let polled = a.poll();
        if let Some(url) = &polled.open {
            // The browser takes the sign-in page. Headless runs only record it.
            let _ = tx.open_url(url);
        }
        let mut dirty = polled.dirty;
        // A request the model just filed opens on the sheet as soon as the sheet is free.
        let free =
            self.carry.is_none() && matches!(self.sheet, Sheet::Closed) && self.session.is_some();
        if free
            && let Some(id) = self
                .assistant
                .as_mut()
                .and_then(|a| a.panel_mut().take_unshown())
        {
            self.review_request(&id);
            dirty = true;
        }
        dirty
    }

    /// Open the sheet on the request `id`, while it waits for the person.
    pub fn review_request(&mut self, id: &RequestId) {
        if self.carry.is_some() || !matches!(self.sheet, Sheet::Closed) || self.session.is_none() {
            return;
        }
        let Some(view) = self.assistant.as_ref().and_then(|a| a.request(id)) else {
            return;
        };
        if view.state != RequestState::Pending {
            self.say("That request is closed.", self.clock);
            return;
        }
        self.show(Sheet::Request(RequestReview {
            request: view.request,
            changes: view.proposal.changes,
            unchecked: unchecked(),
        }));
    }

    /// The Approve button of a request: the engine approves it on a fresh read of the phone and
    /// writes. The same guard as Apply: the sheet's buttons must have been on screen for a moment.
    pub fn approve_request(&mut self) {
        if !self.send_armed() {
            return;
        }
        let Sheet::Request(r) = &self.sheet else {
            return;
        };
        let request = r.request.clone();
        let (Some(a), Some(session)) = (&self.assistant, self.session.take()) else {
            return;
        };
        self.engine.decide(DecideJob {
            session,
            queue: a.queue().clone(),
            request,
        });
        self.show(Sheet::Working(Work {
            job: Job::Apply,
            stage: Stage::Checking,
        }));
    }

    /// The Deny button of a request.
    pub fn deny_request(&mut self) {
        let Sheet::Request(r) = &self.sheet else {
            return;
        };
        let request = r.request.clone();
        if let Some(a) = &self.assistant {
            self.engine.deny(DenyJob {
                queue: a.queue().clone(),
                request,
            });
        }
        self.sheet = Sheet::Closed;
    }

    pub(super) fn chat_denied(&mut self, denied: &Result<(), ToolError>) {
        if denied.is_err() {
            self.say("The request had closed already.", self.clock);
        }
    }

    /// The end of a click on Approve: a write ended, or nothing was sent. Either way the editor
    /// read the phone again, keeping its edits.
    pub(super) fn chat_decided(&mut self, done: Decided) {
        let Decided {
            request: _,
            session,
            loaded,
            result,
        } = done;
        // `base` and `draft` still hold the layouts from before the read.
        let (lost, folded) = match &loaded {
            Ok(r) => (
                crate::changes::lost(&self.base, &self.draft, &self.names, &r.conflicts),
                folded_note(r.folded),
            ),
            Err(_) => (Vec::new(), None),
        };
        let read = loaded.is_ok().then(|| session.observed());
        self.session = Some(session);
        self.sync();
        match result {
            Err(refused) => {
                let mut f = refused_words(&refused);
                f.lost = lost;
                f.notes.extend(folded);
                self.show(Sheet::Done(f));
            }
            Ok(ran) => {
                let Ran {
                    id: _,
                    mut report,
                    changes,
                    planned_on,
                    backup_at,
                    journal_open,
                } = ran;
                self.sent.push(planned_on);
                let extra = self.sent.len().saturating_sub(SENT_KEPT);
                self.sent.drain(..extra);
                let latest = Latest::of(read, report.last_read());
                let clips = web_clip_pages(&self.base, &report.outcome);
                let offer = report.take_restore_offer();
                // What the phone shows is unknown when the read after the write failed.
                self.unchecked |= needs_check(&report.outcome, journal_open) || loaded.is_err();
                let mut finish = with_web_clips(
                    finish_from(&report, backup_at.map(time_text), latest, Job::Apply),
                    &clips,
                    Job::Apply,
                );
                finish.notes.extend(folded);
                finish.lost = lost;
                finish.sent = changes;
                self.attention = offer.map(|offer| Attention {
                    offer,
                    finish: finish.clone(),
                });
                let shown = self
                    .offer_sheet()
                    .map(|f| Finish {
                        lost: finish.lost.clone(),
                        sent: finish.sent.clone(),
                        ..f
                    })
                    .unwrap_or(finish);
                self.show(Sheet::Done(shown));
            }
        }
    }
}

/// tidy's words for an approval that sent nothing.
fn refused_words(r: &Refused) -> Finish {
    match r {
        Refused::Expired => finish_not_sent(
            "The request expired",
            "The approval was not used in time. Nothing was sent. Ask the assistant again.",
        ),
        Refused::Tool(ToolError::Stale) => finish_not_sent(
            "The phone changed since the assistant planned this",
            "Nothing was sent. Ask the assistant to read the Home Screen and plan again.",
        ),
        Refused::Tool(ToolError::Expired) => finish_not_sent(
            "The request expired",
            "Nothing was sent. Ask the assistant again.",
        ),
        Refused::Tool(ToolError::NotPending { .. } | ToolError::NoSuchRequest) => finish_not_sent(
            "The request is not open any more",
            "It was decided or it timed out. Nothing was sent.",
        ),
        Refused::Tool(ToolError::OtherPhone) => finish_not_sent(
            "The request is for another phone",
            "tidy sends nothing to a phone it did not plan for.",
        ),
        Refused::Tool(ToolError::Device { .. }) => finish_not_sent(
            "tidy could not read the phone",
            "Nothing was sent. Check the cable and try again.",
        ),
        Refused::Tool(_) => finish_not_sent(
            "tidy could not approve the request",
            "Nothing was sent. Ask the assistant to plan again.",
        ),
    }
}
