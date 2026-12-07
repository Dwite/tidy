//! The chat thread: the sign-in and the model's tool loop, away from the window's thread.
//!
//! The UI holds a [`ChatLink`]. It sends a command over a channel and reads [`LinkEvent`]s that
//! wake Rune's `poll`, as [`crate::engine::EngineHandle`] does. The thread runs on real time and
//! owns [`tidy_chat::Chat`]: a [`ModelTools`] over the phone, and nothing that can approve or
//! send. A write the model asks for becomes a request in the queue; the person approves it at the
//! sheet, and the engine thread runs it ([`crate::engine`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};

use rune::Waker;
use tidy_chat::{
    Auth, AuthConfig, AuthError, CancellationToken, Chat, ChatConfig, ChatEvent, MemTokenStore,
    SignedIn, TokenStore,
};
use tidy_engine::tools::{AnnotationSource, ApprovalQueue};
use tidy_engine::{JournalReader, ModelTools};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

use crate::demo::DemoPhone;

/// The model name of a ChatGPT sign-in. Not checked against the live service (plan PR 16 ran no
/// real call): `TIDY_MODEL` replaces it for a run. A name the service does not have ends the
/// turn with [`tidy_chat::ChatError::ModelNotFound`], whose notice names `TIDY_MODEL`.
pub const DEFAULT_MODEL: &str = "gpt-5-codex";

/// Where the credential lives, and what the chat and the sign-in talk to.
pub struct ChatSetup {
    pub store: Arc<dyn TokenStore>,
    pub auth: AuthConfig,
    pub chat: ChatConfig,
}

impl ChatSetup {
    /// The app's own setup: the macOS Keychain (elsewhere the credential stays in memory), the
    /// real services.
    #[must_use]
    pub fn production() -> Self {
        #[cfg(target_os = "macos")]
        let store: Arc<dyn TokenStore> =
            Arc::new(tidy_chat::KeychainStore::new("tidy.chatgpt", "default"));
        #[cfg(not(target_os = "macos"))]
        let store: Arc<dyn TokenStore> = Arc::new(MemTokenStore::new());
        let model = std::env::var("TIDY_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.to_owned());
        Self {
            store,
            auth: AuthConfig::default(),
            chat: ChatConfig::new(model),
        }
    }

    /// A setup that keeps the credential in memory, on `auth` and `chat`: tests, with the mock
    /// server's addresses.
    #[must_use]
    pub fn in_memory(auth: AuthConfig, chat: ChatConfig) -> Self {
        Self {
            store: Arc::new(MemTokenStore::new()),
            auth,
            chat,
        }
    }
}

/// What the chat thread reports.
pub enum LinkEvent {
    /// Who is signed in, after a check, a sign-in or a sign-out.
    Status(SignedIn),
    /// The sign-in page: the browser goes there.
    SignInUrl(String),
    SignInFailed(AuthError),
    /// The chat could not start.
    Unavailable,
    /// One event of the running turn.
    Chat(ChatEvent),
}

enum Command {
    SignIn,
    CancelSignIn,
    /// Stop the running turn, wait for its end, forget the conversation and sign out.
    SignOut,
    /// A turn with this text, in conversation `epoch`.
    Send(String, u64),
    Stop,
    /// Stop the running turn, wait for its end and forget the conversation.
    Reset,
}

/// A report, and the conversation it belongs to: `None` for the account, which outlives every
/// conversation.
struct Tagged {
    epoch: Option<u64>,
    event: LinkEvent,
}

#[derive(Clone)]
struct Notifier {
    events: Sender<Tagged>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl Notifier {
    fn send(&self, event: LinkEvent) {
        self.tagged(None, event);
    }

    fn tagged(&self, epoch: Option<u64>, event: LinkEvent) {
        let _ = self.events.send(Tagged { epoch, event });
        let waker = self
            .waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(wake) = waker {
            wake();
        }
    }
}

/// The UI's side of the chat thread.
pub struct ChatLink {
    commands: UnboundedSender<Command>,
    events: Receiver<Tagged>,
    waker: Arc<Mutex<Option<Waker>>>,
    /// The conversation the panel shows. A reset or a sign-out starts the next one, and the
    /// reports of a turn from an earlier one are dropped: a turn that ends after the panel was
    /// cleared adds nothing to it.
    epoch: AtomicU64,
}

impl ChatLink {
    /// Start the thread: a chat over `phone`, reading the journals of `journals` and the marks of
    /// `marks`, and filing its requests in `queue`.
    ///
    /// # Panics
    /// When the OS refuses to start a thread.
    #[must_use]
    pub fn spawn(
        phone: Arc<DemoPhone>,
        journals: Arc<dyn JournalReader>,
        marks: Arc<dyn AnnotationSource>,
        queue: ApprovalQueue,
        setup: ChatSetup,
    ) -> Self {
        let (commands, command_rx) = unbounded_channel();
        let (event_tx, events) = mpsc::channel();
        let waker = Arc::new(Mutex::new(None));
        let notify = Notifier {
            events: event_tx,
            waker: waker.clone(),
        };
        std::thread::Builder::new()
            .name("tidy-chat".to_owned())
            .spawn(move || run(phone, journals, marks, queue, setup, command_rx, &notify))
            .expect("the chat thread starts");
        Self {
            commands,
            events,
            waker,
            epoch: AtomicU64::new(0),
        }
    }

    /// The window's waker, from Rune's `setup`.
    pub fn set_waker(&self, waker: Waker) {
        *self.waker.lock().unwrap_or_else(PoisonError::into_inner) = Some(waker);
    }

    /// Open the browser sign-in ([`LinkEvent::SignInUrl`], then [`LinkEvent::Status`]).
    pub fn sign_in(&self) {
        let _ = self.commands.send(Command::SignIn);
    }

    pub fn cancel_sign_in(&self) {
        let _ = self.commands.send(Command::CancelSignIn);
    }

    /// Sign out and forget the conversation, after the running turn ends.
    pub fn sign_out(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let _ = self.commands.send(Command::SignOut);
    }

    /// Start a turn with the person's text.
    pub fn send(&self, text: String) {
        let epoch = self.epoch.load(Ordering::SeqCst);
        let _ = self.commands.send(Command::Send(text, epoch));
    }

    /// Stop the running turn.
    pub fn stop(&self) {
        let _ = self.commands.send(Command::Stop);
    }

    /// Forget the conversation: the running turn stops first, and nothing of it reports.
    pub fn reset(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let _ = self.commands.send(Command::Reset);
    }

    /// The next event, if one is ready. A report of a turn from an earlier conversation is
    /// skipped.
    pub fn try_event(&self) -> Option<LinkEvent> {
        loop {
            let Tagged { epoch, event } = self.events.try_recv().ok()?;
            if epoch.is_none_or(|e| e == self.epoch.load(Ordering::SeqCst)) {
                return Some(event);
            }
        }
    }
}

fn run(
    phone: Arc<DemoPhone>,
    journals: Arc<dyn JournalReader>,
    marks: Arc<dyn AnnotationSource>,
    queue: ApprovalQueue,
    setup: ChatSetup,
    mut commands: UnboundedReceiver<Command>,
    notify: &Notifier,
) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        notify.send(LinkEvent::Unavailable);
        return;
    };
    rt.block_on(async {
        let Ok(auth) = Auth::new(setup.store, setup.auth) else {
            notify.send(LinkEvent::Unavailable);
            return;
        };
        let tools = ModelTools::new(phone, journals, queue);
        tools.set_annotations(marks);
        let chat = Chat::new(tools, auth.clone(), setup.chat);
        // A failed check reads as signed out: the person can sign in again.
        notify.send(LinkEvent::Status(
            auth.status().await.unwrap_or(SignedIn::No),
        ));
        let mut sign_in: Option<CancellationToken> = None;
        let mut turn: Option<(CancellationToken, JoinHandle<()>)> = None;
        while let Some(command) = commands.recv().await {
            match command {
                Command::SignIn => {
                    if let Some(old) = sign_in.take() {
                        old.cancel();
                    }
                    let token = CancellationToken::new();
                    sign_in = Some(token.clone());
                    tokio::spawn(sign_in_task(auth.clone(), token, notify.clone()));
                }
                Command::CancelSignIn => {
                    if let Some(token) = sign_in.take() {
                        token.cancel();
                    }
                }
                Command::SignOut => {
                    end(&mut turn).await;
                    let _ = auth.sign_out().await;
                    chat.reset();
                    notify.send(LinkEvent::Status(
                        auth.status().await.unwrap_or(SignedIn::No),
                    ));
                }
                Command::Send(text, epoch) => {
                    let mut running = chat.send(text);
                    let token = running.cancel_token();
                    let notify = notify.clone();
                    let task = tokio::spawn(async move {
                        while let Some(event) = running.next().await {
                            notify.tagged(Some(epoch), LinkEvent::Chat(event));
                        }
                    });
                    turn = Some((token, task));
                }
                Command::Stop => {
                    if let Some((token, _)) = &turn {
                        token.cancel();
                    }
                }
                Command::Reset => {
                    end(&mut turn).await;
                    chat.reset();
                }
            }
        }
    });
}

/// Stop the running turn and wait for its end. `Chat::reset` refuses while a turn runs; after
/// this it forgets the conversation. The turn's own events end before its task does.
async fn end(turn: &mut Option<(CancellationToken, JoinHandle<()>)>) {
    if let Some((token, task)) = turn.take() {
        token.cancel();
        let _ = task.await;
    }
}

/// The browser flow: the page, then the callback, then the tokens.
async fn sign_in_task(auth: Auth, cancel: CancellationToken, notify: Notifier) {
    let flow = match auth.begin_sign_in().await {
        Ok(flow) => flow,
        Err(e) => {
            notify.send(LinkEvent::SignInFailed(e));
            return;
        }
    };
    notify.send(LinkEvent::SignInUrl(flow.auth_url().to_owned()));
    match flow.finish(&cancel).await {
        Ok(kind) => notify.send(LinkEvent::Status(kind)),
        // The person gave up: the panel already says signed out.
        Err(AuthError::Cancelled) => {}
        Err(e) => notify.send(LinkEvent::SignInFailed(e)),
    }
}
