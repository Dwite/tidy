//! The chat thread: the sign-in and the model's tool loop, away from the window's thread.
//!
//! The UI holds a [`ChatLink`]. It sends a command over a channel and reads [`LinkEvent`]s that
//! wake Rune's `poll`, as [`crate::engine::EngineHandle`] does. The thread runs on real time and
//! owns [`tidy_chat::Chat`]: a [`ModelTools`] over the phone, and nothing that can approve or
//! send. A write the model asks for becomes a request in the queue; the person approves it at the
//! sheet, and the engine thread runs it ([`crate::engine`]).

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};

use rune::Waker;
use tidy_chat::{
    Auth, AuthConfig, AuthError, CancellationToken, Chat, ChatConfig, ChatEvent, MemTokenStore,
    SignedIn, TokenStore,
};
use tidy_engine::tools::ApprovalQueue;
use tidy_engine::{JournalReader, ModelTools};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::demo::DemoPhone;

/// The model name of a ChatGPT sign-in. Not checked against the live service (plan PR 16 ran no
/// real call): `TIDY_MODEL` replaces it for a run.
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
    SignOut,
    Send(String),
    Stop,
    Reset,
}

#[derive(Clone)]
struct Notifier {
    events: Sender<LinkEvent>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl Notifier {
    fn send(&self, event: LinkEvent) {
        let _ = self.events.send(event);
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
    events: Receiver<LinkEvent>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl ChatLink {
    /// Start the thread: a chat over `phone`, reading the journals of `journals` and filing its
    /// requests in `queue`.
    ///
    /// # Panics
    /// When the OS refuses to start a thread.
    #[must_use]
    pub fn spawn(
        phone: Arc<DemoPhone>,
        journals: Arc<dyn JournalReader>,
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
            .spawn(move || run(phone, journals, queue, setup, command_rx, &notify))
            .expect("the chat thread starts");
        Self {
            commands,
            events,
            waker,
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

    pub fn sign_out(&self) {
        let _ = self.commands.send(Command::SignOut);
    }

    /// Start a turn with the person's text.
    pub fn send(&self, text: String) {
        let _ = self.commands.send(Command::Send(text));
    }

    /// Stop the running turn.
    pub fn stop(&self) {
        let _ = self.commands.send(Command::Stop);
    }

    /// Forget the conversation.
    pub fn reset(&self) {
        let _ = self.commands.send(Command::Reset);
    }

    /// The next event, if one is ready.
    pub fn try_event(&self) -> Option<LinkEvent> {
        self.events.try_recv().ok()
    }
}

fn run(
    phone: Arc<DemoPhone>,
    journals: Arc<dyn JournalReader>,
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
        let chat = Chat::new(
            ModelTools::new(phone, journals, queue),
            auth.clone(),
            setup.chat,
        );
        // A failed check reads as signed out: the person can sign in again.
        notify.send(LinkEvent::Status(
            auth.status().await.unwrap_or(SignedIn::No),
        ));
        let mut sign_in: Option<CancellationToken> = None;
        let mut turn: Option<CancellationToken> = None;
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
                    if let Some(token) = turn.take() {
                        token.cancel();
                    }
                    let _ = auth.sign_out().await;
                    // `reset` refuses while a turn runs; the cancelled turn ends first.
                    chat.reset();
                    notify.send(LinkEvent::Status(
                        auth.status().await.unwrap_or(SignedIn::No),
                    ));
                }
                Command::Send(text) => {
                    let mut running = chat.send(text);
                    turn = Some(running.cancel_token());
                    let notify = notify.clone();
                    tokio::spawn(async move {
                        while let Some(event) = running.next().await {
                            notify.send(LinkEvent::Chat(event));
                        }
                    });
                }
                Command::Stop => {
                    if let Some(token) = &turn {
                        token.cancel();
                    }
                }
                Command::Reset => {
                    chat.reset();
                }
            }
        }
    });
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
