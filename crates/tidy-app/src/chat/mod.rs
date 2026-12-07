//! The assistant: a chat with a model that reads the Home Screen and plans changes (plan PR 16).
//!
//! The model side is `tidy-chat`: it signs in with ChatGPT, streams the answer and runs the
//! model's tool calls over [`ModelTools`](tidy_engine::ModelTools). That crate holds nothing that
//! can approve or send. This is the human side. A change the model asks for lands in the
//! [`ApprovalQueue`] as a request; the approval sheet shows it with tidy's own lines; only the
//! person's click on Approve there moves it on ([`crate::engine`] runs the write through
//! `HumanTools`). The Demo phone is the only phone.
//!
//! - [`ChatPanel`]: what the panel shows, as data.
//! - [`ChatLink`]: the thread that runs the chat, and its events.
//! - [`Assistant`]: both, with the queue the sheet reads.

mod link;
mod panel;

use std::sync::Arc;

use tidy_engine::tools::{AnnotationSource, ApprovalQueue, RequestId, RequestView};
use tidy_engine::{JournalReader, MemStore};

pub use link::{ChatLink, ChatSetup, DEFAULT_MODEL, LinkEvent};
pub use panel::{Account, ChatPanel, Message, Notice, ToolRow, ToolStatus, sign_in_failure};

use crate::demo::DemoPhone;

/// The assistant of one window.
pub struct Assistant {
    panel: ChatPanel,
    link: ChatLink,
    queue: ApprovalQueue,
    /// The panel shows in place of the change list.
    open: bool,
}

impl Assistant {
    /// A chat over `phone`, its requests in a new queue, its journals those of `store`, the
    /// person's marks those `marks` publishes ([`crate::marks::Marks::source`]).
    #[must_use]
    pub fn start(
        phone: Arc<DemoPhone>,
        store: &MemStore,
        marks: Arc<dyn AnnotationSource>,
        setup: ChatSetup,
    ) -> Self {
        let queue = ApprovalQueue::default();
        let journals: Arc<dyn JournalReader> = Arc::new(store.clone());
        Self {
            panel: ChatPanel::new(),
            link: ChatLink::spawn(phone, journals, marks, queue.clone(), setup),
            queue,
            open: false,
        }
    }

    /// Whether the panel shows.
    #[must_use]
    pub fn open(&self) -> bool {
        self.open
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    #[must_use]
    pub fn panel(&self) -> &ChatPanel {
        &self.panel
    }

    pub fn panel_mut(&mut self) -> &mut ChatPanel {
        &mut self.panel
    }

    #[must_use]
    pub fn link(&self) -> &ChatLink {
        &self.link
    }

    /// The requests the model filed. The engine thread decides them.
    #[must_use]
    pub fn queue(&self) -> &ApprovalQueue {
        &self.queue
    }

    /// A request as the queue holds it now.
    #[must_use]
    pub fn request(&self, id: &RequestId) -> Option<RequestView> {
        self.queue.status(id)
    }

    /// Fold what the chat thread reported since the last call into the panel. Returns whether
    /// the view must run, and the sign-in page when the browser is wanted there.
    pub fn poll(&mut self) -> Polled {
        let mut polled = Polled::default();
        while let Some(event) = self.link.try_event() {
            if let LinkEvent::SignInUrl(url) = &event {
                polled.open = Some(url.clone());
            }
            polled.dirty |= self.panel.apply(event);
        }
        polled
    }

    /// The person pressed Send: start the turn when the panel takes the text.
    pub fn send(&mut self) -> bool {
        match self.panel.submit() {
            Some(text) => {
                self.link.send(text);
                true
            }
            None => false,
        }
    }

    pub fn sign_in(&mut self) {
        self.panel.signing_in();
        self.link.sign_in();
    }

    pub fn cancel_sign_in(&mut self) {
        self.panel.sign_in_cancelled();
        self.link.cancel_sign_in();
    }

    pub fn sign_out(&mut self) {
        self.panel.clear();
        self.link.sign_out();
    }

    pub fn new_chat(&mut self) {
        if !self.panel.busy() {
            self.panel.clear();
            self.link.reset();
        }
    }
}

/// What a poll of the chat thread found.
#[derive(Default)]
pub struct Polled {
    pub dirty: bool,
    /// The sign-in page, for the browser.
    pub open: Option<String>,
}
