//! One request to the Responses API: send with retries, then read the event stream.
//!
//! Retries cover only the time before the answer starts (a 429, a 5xx, a timeout, a network
//! error). A 401 on a ChatGPT sign-in refreshes the token once and sends again. Once the
//! stream is flowing, a failure ends the turn: text already shown is never sent twice.
//! Nothing here logs; no error carries a token or a body.

use std::time::Duration;

use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::auth::{Auth, Bearer};
use crate::config::ChatConfig;
use crate::creds::SignedIn;
use crate::event::{ChatError, ChatEvent};
use crate::http;
use crate::retry;
use crate::sse::SseReader;
use crate::wire::{self, Wire};

/// What a request needs, borrowed for one turn.
pub struct Link<'a> {
    pub auth: &'a Auth,
    pub http: &'a reqwest::Client,
    pub cfg: &'a ChatConfig,
    pub cancel: &'a CancellationToken,
}

/// A wait that the user's cancel ends.
async fn sleep(link: &Link<'_>, d: Duration) -> Result<(), ChatError> {
    tokio::select! {
        () = link.cancel.cancelled() => Err(ChatError::Cancelled),
        () = tokio::time::sleep(d) => Ok(()),
    }
}

fn endpoint(cfg: &ChatConfig, bearer: &Bearer) -> String {
    let base = match bearer.kind() {
        SignedIn::ChatGpt => &cfg.chatgpt_base_url,
        _ => &cfg.api_base_url,
    };
    format!("{}/responses", base.trim_end_matches('/'))
}

/// Send `body` and give the response whose status is 2xx.
pub async fn open(link: &Link<'_>, body: &Value) -> Result<reqwest::Response, ChatError> {
    let limits = &link.cfg.limits;
    let mut retries = 0u32;
    let mut refreshed = false;
    loop {
        let bearer = link.auth.bearer().await?;
        let mut req = link
            .http
            .post(endpoint(link.cfg, &bearer))
            .bearer_auth(bearer.token.expose())
            .header("Accept", "text/event-stream")
            .header("originator", &link.cfg.originator)
            .json(body);
        if let Some(id) = &bearer.account_id {
            req = req.header("chatgpt-account-id", id);
        }
        let sent = tokio::select! {
            () = link.cancel.cancelled() => return Err(ChatError::Cancelled),
            r = tokio::time::timeout(limits.request_timeout, req.send()) => r,
        };
        let resp = match sent {
            Ok(Ok(resp)) => resp,
            failed => {
                let why = if failed.is_err() {
                    ChatError::Timeout
                } else {
                    ChatError::Network
                };
                if retries >= limits.max_retries {
                    return Err(why);
                }
                let wait = retry::delay(retries, None, limits.backoff_base, limits.backoff_max);
                retries += 1;
                sleep(link, wait).await?;
                continue;
            }
        };
        let status = resp.status().as_u16();
        if resp.status().is_success() {
            return Ok(resp);
        }
        if status == 401 {
            if bearer.kind() == SignedIn::ChatGpt && !refreshed {
                refreshed = true;
                link.auth.refresh_after_unauthorized(&bearer).await?;
                continue;
            }
            return Err(ChatError::Unauthorized);
        }
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(retry::parse_retry_after);
        let code = http::error_code(&http::read_capped(resp, 8192).await);
        if code.as_deref().is_some_and(retry::is_quota_code) {
            return Err(ChatError::QuotaExhausted);
        }
        if status == 404 || code.as_deref() == Some("model_not_found") {
            return Err(ChatError::ModelNotFound);
        }
        if !retry::retryable(status) {
            return Err(ChatError::Http(status));
        }
        if retries >= limits.max_retries {
            return Err(ChatError::Overloaded(status));
        }
        let wait = retry::delay(
            retries,
            retry_after,
            limits.backoff_base,
            limits.backoff_max,
        );
        retries += 1;
        sleep(link, wait).await?;
    }
}

/// Send one event to the UI. A UI that stopped listening ends the turn.
pub async fn emit(tx: &mpsc::Sender<ChatEvent>, ev: ChatEvent) -> Result<(), ChatError> {
    tx.send(ev).await.map_err(|_| ChatError::Cancelled)
}

/// Read the stream to `response.completed`. Text deltas go to `tx` as they come; the finished
/// output items are returned. A stream that ends before `response.completed`, goes quiet, or is
/// not valid ends the turn.
pub async fn read(
    link: &Link<'_>,
    resp: reqwest::Response,
    tx: &mpsc::Sender<ChatEvent>,
) -> Result<Vec<Value>, ChatError> {
    let idle = link.cfg.limits.stream_idle_timeout;
    let mut reader = SseReader::new(link.cfg.limits.max_event_bytes);
    let mut bytes = resp.bytes_stream();
    let mut items = Vec::new();
    loop {
        let next = tokio::select! {
            () = link.cancel.cancelled() => return Err(ChatError::Cancelled),
            n = tokio::time::timeout(idle, bytes.next()) => n,
        };
        let chunk = match next {
            Err(_) => return Err(ChatError::Timeout),
            Ok(None) => return Err(ChatError::BadStream),
            Ok(Some(Err(_))) => return Err(ChatError::Network),
            Ok(Some(Ok(c))) => c,
        };
        for ev in reader.push(&chunk).map_err(|_| ChatError::BadStream)? {
            match wire::parse(&ev)? {
                Wire::TextDelta(d) => emit(tx, ChatEvent::TextDelta(d)).await?,
                Wire::ItemDone(i) => items.push(i),
                Wire::Completed => return Ok(items),
                Wire::Ignore => {}
            }
        }
    }
}
