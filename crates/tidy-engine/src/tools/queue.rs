//! The approval queue: requests a model filed, waiting for a human (O§9).
//!
//! A request binds the phone, the exact phone state the proposal was planned on (its content
//! digest and grid, the base of an [`Approval`](crate::Approval)), the ops, and the proposal
//! itself so the app can show it. Every part is plain data that means the same in any process:
//! the approving side plans the ops again on a fresh read and shows tidy's own change lines from
//! that plan. Only the human side moves a request out of `pending`; the model side files and
//! reads.
//!
//! Every transition goes through [`next`], one pure function, so the states have one table:
//!
//! | from | event | to |
//! | --- | --- | --- |
//! | `pending` | approve | `approved` |
//! | `pending` or `approved` | deny | `denied` |
//! | `pending` | the phone no longer holds the base | `stale` |
//! | `pending` or `approved` | its time ran out | `expired` |
//! | `approved` | the write starts | `applying` |
//! | `applying` | the write ran | `done` |
//!
//! `applying` has no deadline: a write that started runs to its end, and its request ends
//! `done`, never `expired`. Any other pair is refused, and the request stays as it is.
//!
//! One proposal makes one request: filing the same phone, base and ops while a request for them
//! is open returns that request. The queue holds at most [`MAX_REQUESTS`].
//!
//! In memory: one queue serves one process (the app and its chat). A queue that other processes
//! share is plan PR 13; it stores what [`Request`] holds, which has no process-local part.

// Without `human-gate` nothing moves a request out of `pending`: only the model side is built.
#![cfg_attr(not(feature = "human-gate"), allow(dead_code))]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tidy_core::{ContentDigest, Grid, RawReply, Udid};
use tokio::time::Instant;

use super::error::ToolError;
use super::view::{ApprovalVia, EditOp, ProposalView, RequestId, RequestState, RequestView};

/// Most requests a queue keeps, final ones included. Filing past it drops the oldest final one,
/// and is refused when every one is still open.
pub const MAX_REQUESTS: usize = 32;

/// How long a request waits for a human, and how long an approval waits for its write.
pub const DEFAULT_TTL: Duration = Duration::from_mins(10);

/// What happens to a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueueEvent {
    Approve(ApprovalVia),
    Deny,
    /// The phone no longer holds the request's base.
    Drifted,
    /// The request's time ran out.
    TimedOut,
    /// The approved write starts.
    Start,
    /// The write ended with this outcome word.
    Ran(&'static str),
}

/// The state after `event`, or `None` when `event` does not apply to `state`.
pub(crate) fn next(state: &RequestState, event: QueueEvent) -> Option<RequestState> {
    use RequestState as S;
    match (state, event) {
        (S::Pending, QueueEvent::Approve(via)) => Some(S::Approved { via }),
        (S::Pending | S::Approved { .. }, QueueEvent::Deny) => Some(S::Denied),
        (S::Pending, QueueEvent::Drifted) => Some(S::Stale),
        (S::Pending | S::Approved { .. }, QueueEvent::TimedOut) => Some(S::Expired),
        (S::Approved { via }, QueueEvent::Start) => Some(S::Applying { via: *via }),
        (S::Applying { .. }, QueueEvent::Ran(word)) => Some(S::Done {
            outcome: word.to_owned(),
        }),
        _ => None,
    }
}

/// A request as the queue keeps it.
#[derive(Clone)]
pub(crate) struct Request {
    pub(crate) udid: Udid,
    /// The reply the proposal was planned on: the session an approval plans again comes from a
    /// fresh read with this content.
    pub(crate) base: ContentDigest,
    pub(crate) grid: Arc<Grid>,
    pub(crate) ops: Vec<EditOp>,
    /// The proposal as the model saw it. Its `changes` are tidy's lines from the model side's
    /// plan; an approval plans again and must find the same lines.
    pub(crate) proposal: ProposalView,
    pub(crate) state: RequestState,
    /// When the current state stops being valid: the end of `pending` or of `approved`.
    /// `applying` and the final states have none.
    pub(crate) deadline: Instant,
}

impl Request {
    fn view(&self, id: &RequestId) -> RequestView {
        RequestView {
            request: id.clone(),
            state: self.state.clone(),
            proposal: self.proposal.clone(),
        }
    }
}

struct State {
    ttl: Duration,
    /// In filing order (ids are random, so the order is kept beside them).
    order: Vec<RequestId>,
    requests: BTreeMap<RequestId, Request>,
}

impl State {
    /// Time out every request whose deadline passed.
    fn tick(&mut self, now: Instant) {
        for r in self.requests.values_mut() {
            if now >= r.deadline
                && let Some(s) = next(&r.state, QueueEvent::TimedOut)
            {
                r.state = s;
            }
        }
    }
}

/// Requests for a human, shared by clones. See the module docs.
#[derive(Clone)]
pub struct ApprovalQueue(Arc<Mutex<State>>);

impl std::fmt::Debug for ApprovalQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.lock();
        f.debug_struct("ApprovalQueue")
            .field("ttl", &s.ttl)
            .field("requests", &s.requests.len())
            .finish()
    }
}

impl Default for ApprovalQueue {
    fn default() -> Self {
        Self::new(DEFAULT_TTL)
    }
}

impl ApprovalQueue {
    /// A queue whose requests wait `ttl` for a human, and whose approvals wait `ttl` for their
    /// write.
    pub fn new(ttl: Duration) -> Self {
        Self(Arc::new(Mutex::new(State {
            ttl,
            order: Vec::new(),
            requests: BTreeMap::new(),
        })))
    }

    /// How long a request waits for a human, and an approval for its write.
    pub fn ttl(&self) -> Duration {
        self.lock().ttl
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One request, as it is now.
    pub fn status(&self, id: &RequestId) -> Option<RequestView> {
        let mut s = self.lock();
        s.tick(Instant::now());
        s.requests.get(id).map(|r| r.view(id))
    }

    /// Every request, oldest first.
    pub fn list(&self) -> Vec<RequestView> {
        let mut s = self.lock();
        s.tick(Instant::now());
        s.order
            .iter()
            .filter_map(|id| s.requests.get(id).map(|r| r.view(id)))
            .collect()
    }

    /// File a `pending` request. When a request for the same phone, base, grid and ops is
    /// still open (`pending`, `approved` or `applying`), returns that one instead: one change,
    /// one request, however often a model asks.
    pub(crate) fn file(&self, req: FiledRequest) -> Result<RequestView, ToolError> {
        let mut s = self.lock();
        let now = Instant::now();
        s.tick(now);
        let base = req.base.content_digest();
        let open = s.order.iter().find_map(|id| {
            let r = s.requests.get(id)?;
            (!r.state.is_final()
                && r.udid.same_device(&req.udid)
                && r.base == base
                && *r.grid == *req.grid
                && r.ops == req.proposal.ops)
                .then(|| r.view(id))
        });
        if let Some(view) = open {
            return Ok(view);
        }
        if s.requests.len() >= MAX_REQUESTS {
            let oldest_final = s
                .order
                .iter()
                .position(|id| s.requests.get(id).is_some_and(|r| r.state.is_final()));
            let Some(at) = oldest_final else {
                return Err(ToolError::TooMany {
                    what: "open requests".to_owned(),
                });
            };
            let id = s.order.remove(at);
            s.requests.remove(&id);
        }
        let id = new_request_id();
        let r = Request {
            udid: req.udid,
            base,
            grid: req.grid,
            ops: req.proposal.ops.clone(),
            proposal: req.proposal,
            state: RequestState::Pending,
            deadline: now + s.ttl,
        };
        let view = r.view(&id);
        s.order.push(id.clone());
        s.requests.insert(id, r);
        Ok(view)
    }

    /// A copy of a request that is still `pending`, to plan the approval on.
    pub(crate) fn pending(&self, id: &RequestId) -> Result<Request, ToolError> {
        let mut s = self.lock();
        s.tick(Instant::now());
        let r = s.requests.get(id).ok_or(ToolError::NoSuchRequest)?;
        match &r.state {
            RequestState::Pending => Ok(r.clone()),
            RequestState::Expired => Err(ToolError::Expired),
            other => Err(ToolError::NotPending {
                request: id.clone(),
                state: other.clone(),
            }),
        }
    }

    /// Move a request by `event`. The request keeps its state when `event` does not apply.
    pub(crate) fn step(&self, id: &RequestId, event: QueueEvent) -> Result<RequestView, ToolError> {
        let mut s = self.lock();
        let now = Instant::now();
        s.tick(now);
        let ttl = s.ttl;
        let r = s.requests.get_mut(id).ok_or(ToolError::NoSuchRequest)?;
        let Some(state) = next(&r.state, event) else {
            return Err(match r.state {
                RequestState::Expired => ToolError::Expired,
                _ => ToolError::NotPending {
                    request: id.clone(),
                    state: r.state.clone(),
                },
            });
        };
        if matches!(state, RequestState::Approved { .. }) {
            r.deadline = now + ttl;
        }
        // Only `pending` and `approved` time out (`next`), so the deadline of any other state is
        // never read.
        r.state = state;
        Ok(r.view(id))
    }
}

/// What the model side files.
pub(crate) struct FiledRequest {
    pub(crate) udid: Udid,
    pub(crate) base: RawReply,
    pub(crate) grid: Arc<Grid>,
    pub(crate) proposal: ProposalView,
}

/// `r-` and 16 random lowercase hex digits: a valid [`ApplyId`](crate::ApplyId), and not
/// guessable from another request's id.
fn new_request_id() -> RequestId {
    let mut b = [0u8; 8];
    // A failed random source still gives a unique id within the queue: the counter part.
    if getrandom::fill(&mut b).is_err() {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        b = N
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .to_be_bytes();
    }
    RequestId(b.iter().fold(String::from("r-"), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use RequestState as S;

    const ALL_EVENTS: [QueueEvent; 7] = [
        QueueEvent::Approve(ApprovalVia::AppSheet),
        QueueEvent::Approve(ApprovalVia::CliTty),
        QueueEvent::Deny,
        QueueEvent::Drifted,
        QueueEvent::TimedOut,
        QueueEvent::Start,
        QueueEvent::Ran("verified"),
    ];

    fn states() -> Vec<RequestState> {
        vec![
            S::Pending,
            S::Approved {
                via: ApprovalVia::AppSheet,
            },
            S::Applying {
                via: ApprovalVia::AppSheet,
            },
            S::Denied,
            S::Expired,
            S::Stale,
            S::Done {
                outcome: "verified".to_owned(),
            },
        ]
    }

    #[test]
    fn pending_goes_to_every_decision() {
        assert_eq!(
            next(&S::Pending, QueueEvent::Approve(ApprovalVia::CliTty)),
            Some(S::Approved {
                via: ApprovalVia::CliTty
            })
        );
        assert_eq!(next(&S::Pending, QueueEvent::Deny), Some(S::Denied));
        assert_eq!(next(&S::Pending, QueueEvent::Drifted), Some(S::Stale));
        assert_eq!(next(&S::Pending, QueueEvent::TimedOut), Some(S::Expired));
        assert_eq!(next(&S::Pending, QueueEvent::Start), None);
        assert_eq!(next(&S::Pending, QueueEvent::Ran("verified")), None);
    }

    #[test]
    fn approved_starts_is_denied_or_expires() {
        let a = S::Approved {
            via: ApprovalVia::AppSheet,
        };
        assert_eq!(
            next(&a, QueueEvent::Start),
            Some(S::Applying {
                via: ApprovalVia::AppSheet
            })
        );
        assert_eq!(next(&a, QueueEvent::Deny), Some(S::Denied));
        assert_eq!(next(&a, QueueEvent::TimedOut), Some(S::Expired));
        for e in [
            QueueEvent::Approve(ApprovalVia::AppSheet),
            QueueEvent::Drifted,
            QueueEvent::Ran("verified"),
        ] {
            assert_eq!(next(&a, e), None, "{e:?}");
        }
    }

    /// A write that started has no deadline and no way back: only its end moves it.
    #[test]
    fn applying_only_ends_done() {
        let a = S::Applying {
            via: ApprovalVia::CliTty,
        };
        assert_eq!(
            next(&a, QueueEvent::Ran("aborted")),
            Some(S::Done {
                outcome: "aborted".to_owned()
            })
        );
        for e in ALL_EVENTS
            .into_iter()
            .filter(|e| !matches!(e, QueueEvent::Ran(_)))
        {
            assert_eq!(next(&a, e), None, "{e:?}");
        }
    }

    #[test]
    fn final_states_never_move() {
        for s in states().into_iter().filter(RequestState::is_final) {
            for e in ALL_EVENTS {
                assert_eq!(next(&s, e), None, "{s:?} on {e:?}");
            }
        }
    }

    #[test]
    fn the_table_has_no_other_move() {
        let mut moves = 0;
        for s in states() {
            for e in ALL_EVENTS {
                moves += usize::from(next(&s, e).is_some());
            }
        }
        // pending: 2 approvals, deny, drifted, timed out; approved: start, deny, timed out;
        // applying: ran.
        assert_eq!(moves, 9);
    }

    /// A request for `ops` on an empty reply, filed by proposal `p<n>`.
    fn filed(n: u32, item: &str) -> FiledRequest {
        let mut bytes = Vec::new();
        plist::Value::Array(Vec::new())
            .to_writer_binary(&mut bytes)
            .unwrap();
        FiledRequest {
            udid: Udid::parse("00008110-001A2B3C4D5E6F70").unwrap(),
            base: RawReply::parse(bytes.into()).unwrap(),
            grid: Arc::new(Grid::default()),
            proposal: ProposalView {
                proposal: super::super::view::ProposalId(format!("p{n}")),
                base: String::new(),
                ops: vec![EditOp::Unpin {
                    item: item.to_owned(),
                }],
                changes: Vec::new(),
                notice: String::new(),
            },
        }
    }

    /// The same base and ops from two proposals, asked many times, make one request.
    #[test]
    fn the_same_change_files_one_request() {
        let q = ApprovalQueue::default();
        let first = q.file(filed(1, "a")).unwrap();
        for n in 2..100 {
            assert_eq!(q.file(filed(n, "a")).unwrap().request, first.request);
        }
        assert_eq!(q.list().len(), 1);
        let other = q.file(filed(100, "b")).unwrap();
        assert_ne!(other.request, first.request, "other ops, another request");
        // A request that ended frees its change: asking again files a new one.
        q.step(&first.request, QueueEvent::Deny).unwrap();
        assert_ne!(q.file(filed(101, "a")).unwrap().request, first.request);
    }

    /// A flood of requests for the same change takes one slot. Distinct open requests stop at
    /// the cap, and a final one makes room.
    #[test]
    fn the_cap_holds_open_requests_only() {
        let q = ApprovalQueue::default();
        let mut ids = Vec::new();
        for n in 0..MAX_REQUESTS {
            let item = format!("i{n}");
            ids.push(q.file(filed(1, &item)).unwrap().request);
            q.file(filed(2, &item)).unwrap();
        }
        assert_eq!(q.list().len(), MAX_REQUESTS);
        let refused = q.file(filed(3, "one more"));
        assert!(
            matches!(refused, Err(ToolError::TooMany { .. })),
            "the cap holds"
        );
        assert_eq!(
            q.file(filed(4, "i5")).unwrap().request,
            ids[5],
            "an open change is found, not refused"
        );
        q.step(&ids[0], QueueEvent::Deny).unwrap();
        q.file(filed(5, "one more")).unwrap();
        assert!(q.status(&ids[0]).is_none(), "the final one made room");
        assert_eq!(q.list().len(), MAX_REQUESTS);
    }

    #[test]
    fn request_ids_are_apply_ids() {
        let id = new_request_id();
        assert!(crate::ApplyId::parse(&id.0).is_ok(), "{}", id.0);
        assert_ne!(new_request_id(), id);
    }
}
