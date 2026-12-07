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
//! Two stores, one logic. [`ApprovalQueue::new`] keeps requests in memory: one queue serves one
//! process (the app and its chat). [`ApprovalQueue::open`] keeps them in a directory, one file
//! per request, so a model process (MCP) files and a human process (`tidy approve`) decides
//! (`queue_files`). Both run the same code on the same [`State`]; the file store only loads the
//! state under a lock before each call and writes back what changed. A file holds what
//! [`Request`] holds, and nothing process-local: times are milliseconds on a clock both
//! processes read (the wall clock, moved by tokio's clock when a test pauses it).
//!
//! Filing and reading are the model side's. Moving a request out of `pending` is
//! `pub(crate)` and used by the human side only, whichever store the queue has.

// Without `human-gate` nothing moves a request out of `pending`: only the model side is built.
#![cfg_attr(not(feature = "human-gate"), allow(dead_code))]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tidy_core::{ContentDigest, Grid, GridDigest, RawReply, Udid};
use tokio::time::Instant;

use super::error::ToolError;
use super::queue_files::{DirStore, phone_key};
use super::view::{ApprovalVia, EditOp, ProposalView, RequestId, RequestState, RequestView};

/// Most requests a queue keeps, final ones included. Filing past it drops the oldest final one,
/// and is refused when every one is still open.
pub const MAX_REQUESTS: usize = 32;

/// The directory of a state root that holds the requests of a directory queue
/// ([`ApprovalQueue::open_in`]).
pub const QUEUE_DIR: &str = "requests";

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
    /// The phone, by [`phone_key`](super::queue_files::phone_key): no UDID is kept.
    pub(crate) phone: String,
    /// The reply the proposal was planned on: the session an approval plans again comes from a
    /// fresh read with this content.
    pub(crate) base: ContentDigest,
    /// The grid the proposal was planned on, by its digest: it means the same in any process.
    pub(crate) grid: GridDigest,
    pub(crate) ops: Vec<EditOp>,
    /// The proposal as the model saw it. Its `changes` are tidy's lines from the model side's
    /// plan; an approval plans again and must find the same lines.
    pub(crate) proposal: ProposalView,
    pub(crate) state: RequestState,
    /// When the current state stops being valid: the end of `pending` or of `approved`, in
    /// milliseconds on the queue's clock. `applying` and the final states have none.
    pub(crate) deadline: u64,
    /// Filing order: a later request has a larger number.
    pub(crate) seq: u64,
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

/// Every request, and the number the next one takes.
#[derive(Default)]
pub(super) struct State {
    pub(super) requests: BTreeMap<RequestId, Request>,
    pub(super) next_seq: u64,
}

impl State {
    /// Time out every request whose deadline passed.
    fn tick(&mut self, now: u64) {
        for r in self.requests.values_mut() {
            if now >= r.deadline
                && let Some(s) = next(&r.state, QueueEvent::TimedOut)
            {
                r.state = s;
            }
        }
    }

    /// The requests in filing order.
    fn ordered(&self) -> Vec<(&RequestId, &Request)> {
        let mut all: Vec<_> = self.requests.iter().collect();
        all.sort_by_key(|(_, r)| r.seq);
        all
    }
}

/// Milliseconds since an epoch both processes of a file queue share: the wall clock when the
/// queue opened, moved on by tokio's clock. A test that pauses tokio's time moves it with
/// `advance`. A memory queue has no other process, so its epoch is its own start.
struct Clock {
    start: Instant,
    epoch_ms: u64,
}

impl Clock {
    fn new(epoch_ms: u64) -> Self {
        Self {
            start: Instant::now(),
            epoch_ms,
        }
    }

    fn now(&self) -> u64 {
        let elapsed = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.epoch_ms.saturating_add(elapsed)
    }
}

enum Store {
    Memory(Mutex<State>),
    Dir(DirStore),
}

struct Shared {
    ttl: Duration,
    clock: Clock,
    store: Store,
}

/// Requests for a human, shared by clones. See the module docs.
#[derive(Clone)]
pub struct ApprovalQueue(Arc<Shared>);

impl std::fmt::Debug for ApprovalQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalQueue")
            .field("ttl", &self.0.ttl)
            .field(
                "store",
                &match self.0.store {
                    Store::Memory(_) => "memory",
                    Store::Dir(_) => "directory",
                },
            )
            .finish()
    }
}

impl Default for ApprovalQueue {
    fn default() -> Self {
        Self::new(DEFAULT_TTL)
    }
}

impl ApprovalQueue {
    /// A queue in memory whose requests wait `ttl` for a human, and whose approvals wait `ttl`
    /// for their write.
    pub fn new(ttl: Duration) -> Self {
        Self(Arc::new(Shared {
            ttl,
            clock: Clock::new(0),
            store: Store::Memory(Mutex::new(State::default())),
        }))
    }

    /// A queue in the directory `dir` (made if missing, private to the user), shared with every
    /// process that opens the same directory: the model side files and reads, the human side
    /// decides. See the module docs. `ttl` is the wait this process gives the requests it files
    /// and the approvals it makes.
    pub fn open(dir: impl Into<PathBuf>, ttl: Duration) -> Result<Self, ToolError> {
        let store = DirStore::open(dir.into())?;
        Ok(Self(Arc::new(Shared {
            ttl,
            clock: Clock::new(super::queue_files::wall_ms()),
            store: Store::Dir(store),
        })))
    }

    /// The queue of a state root: [`QUEUE_DIR`] under it. `tidy mcp` and `tidy approve` both open
    /// it this way, so they find one directory.
    pub fn open_in(root: impl AsRef<std::path::Path>, ttl: Duration) -> Result<Self, ToolError> {
        Self::open(root.as_ref().join(QUEUE_DIR), ttl)
    }

    /// How long a request waits for a human, and an approval for its write.
    pub fn ttl(&self) -> Duration {
        self.0.ttl
    }

    /// Run `f` on the queue's state, alone: a memory queue holds its mutex, a directory queue
    /// holds the directory's lock and writes back what `f` changed, also when `f` returns an
    /// error (a request that timed out stays timed out). Every request whose time ran out is
    /// timed out first.
    fn with<R>(&self, f: impl FnOnce(&mut State, u64) -> R) -> Result<R, ToolError> {
        let now = self.0.clock.now();
        let run = |s: &mut State| {
            s.tick(now);
            f(s, now)
        };
        match &self.0.store {
            Store::Memory(m) => Ok(run(&mut m.lock().unwrap_or_else(PoisonError::into_inner))),
            Store::Dir(d) => d.with(run),
        }
    }

    /// One request, as it is now. `None` when there is none, and when a directory queue cannot
    /// be read ([`ApprovalQueue::try_status`] tells those apart).
    pub fn status(&self, id: &RequestId) -> Option<RequestView> {
        self.try_status(id).ok().flatten()
    }

    /// One request, as it is now: `Ok(None)` when there is none.
    pub fn try_status(&self, id: &RequestId) -> Result<Option<RequestView>, ToolError> {
        self.with(|s, _| s.requests.get(id).map(|r| r.view(id)))
    }

    /// Every request, oldest first. Empty when a directory queue cannot be read
    /// ([`ApprovalQueue::try_list`] tells those apart).
    pub fn list(&self) -> Vec<RequestView> {
        self.try_list().unwrap_or_default()
    }

    /// Every request, oldest first.
    pub fn try_list(&self) -> Result<Vec<RequestView>, ToolError> {
        self.with(|s, _| s.ordered().into_iter().map(|(id, r)| r.view(id)).collect())
    }

    /// File a `pending` request. When a request for the same phone, base, grid and ops is
    /// still open (`pending`, `approved` or `applying`), returns that one instead: one change,
    /// one request, however often a model asks.
    pub(crate) fn file(&self, req: FiledRequest) -> Result<RequestView, ToolError> {
        let base = req.base.content_digest();
        let grid = req.grid.digest();
        let phone = phone_key(&req.udid);
        let ttl_ms = u64::try_from(self.0.ttl.as_millis()).unwrap_or(u64::MAX);
        self.with(|s, now| {
            let open = s.ordered().into_iter().find_map(|(id, r)| {
                (!r.state.is_final()
                    && r.phone == phone
                    && r.base == base
                    && r.grid == grid
                    && r.ops == req.proposal.ops)
                    .then(|| r.view(id))
            });
            if let Some(view) = open {
                return Ok(view);
            }
            if s.requests.len() >= MAX_REQUESTS {
                let oldest_final = s
                    .ordered()
                    .into_iter()
                    .find_map(|(id, r)| r.state.is_final().then(|| id.clone()));
                let Some(id) = oldest_final else {
                    return Err(ToolError::TooMany {
                        what: "open requests".to_owned(),
                    });
                };
                s.requests.remove(&id);
            }
            let id = new_request_id();
            let seq = s.next_seq;
            s.next_seq += 1;
            let r = Request {
                phone,
                base,
                grid,
                ops: req.proposal.ops.clone(),
                proposal: req.proposal,
                state: RequestState::Pending,
                deadline: now.saturating_add(ttl_ms),
                seq,
            };
            let view = r.view(&id);
            s.requests.insert(id, r);
            Ok(view)
        })?
    }

    /// A copy of a request that is still `pending`, to plan the approval on.
    pub(crate) fn pending(&self, id: &RequestId) -> Result<Request, ToolError> {
        self.with(|s, _| {
            let r = s.requests.get(id).ok_or(ToolError::NoSuchRequest)?;
            match &r.state {
                RequestState::Pending => Ok(r.clone()),
                RequestState::Expired => Err(ToolError::Expired),
                other => Err(ToolError::NotPending {
                    request: id.clone(),
                    state: other.clone(),
                }),
            }
        })?
    }

    /// Move a request by `event`. The request keeps its state when `event` does not apply.
    pub(crate) fn step(&self, id: &RequestId, event: QueueEvent) -> Result<RequestView, ToolError> {
        let ttl_ms = u64::try_from(self.0.ttl.as_millis()).unwrap_or(u64::MAX);
        self.with(|s, now| {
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
                r.deadline = now.saturating_add(ttl_ms);
            }
            // Only `pending` and `approved` time out (`next`), so the deadline of any other
            // state is never read.
            r.state = state;
            Ok(r.view(id))
        })?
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

    /// A fresh directory under the system temp folder, removed on drop.
    struct Dir(std::path::PathBuf);

    impl Dir {
        fn new() -> Self {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("tidy-queue-{}-{n}", std::process::id()));
            Self(p)
        }

        fn queue(&self) -> ApprovalQueue {
            ApprovalQueue::open(&self.0, DEFAULT_TTL).unwrap()
        }

        fn names(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Two handles on one directory stand for two processes: what one files the other sees, what
    /// one decides the other reads, and the same change from both is one request.
    #[test]
    fn two_handles_on_one_directory_share_requests() {
        let dir = Dir::new();
        let (model, human) = (dir.queue(), dir.queue());
        let first = model.file(filed(1, "a")).unwrap();
        assert_eq!(first.state, RequestState::Pending);
        assert_eq!(human.list().len(), 1);
        assert!(human.status(&first.request).unwrap().proposal == first.proposal);
        assert_eq!(
            human.file(filed(2, "a")).unwrap().request,
            first.request,
            "the same change from the other handle is the same request"
        );
        human
            .step(&first.request, QueueEvent::Approve(ApprovalVia::CliTty))
            .unwrap();
        assert_eq!(
            model.status(&first.request).unwrap().state,
            RequestState::Approved {
                via: ApprovalVia::CliTty
            }
        );
        // A step the table refuses leaves the file as it was.
        assert!(
            human
                .step(&first.request, QueueEvent::Approve(ApprovalVia::CliTty))
                .is_err()
        );
        human.step(&first.request, QueueEvent::Start).unwrap();
        human
            .step(&first.request, QueueEvent::Ran("verified"))
            .unwrap();
        let done = model.status(&first.request).unwrap().state;
        assert_eq!(
            done,
            RequestState::Done {
                outcome: "verified".to_owned()
            }
        );
        // A queue opened later reads the same.
        assert_eq!(dir.queue().list().len(), 1);
    }

    /// Time is on the clock both handles read, so a request that waited too long expires for the
    /// reader that did not file it, and a request that started applying never does.
    #[tokio::test(start_paused = true)]
    async fn a_directory_request_expires_on_the_shared_clock() {
        let dir = Dir::new();
        let (model, human) = (dir.queue(), dir.queue());
        let waiting = model.file(filed(1, "a")).unwrap();
        let applying = model.file(filed(2, "b")).unwrap();
        human
            .step(
                &applying.request,
                QueueEvent::Approve(ApprovalVia::AppSheet),
            )
            .unwrap();
        human.step(&applying.request, QueueEvent::Start).unwrap();

        tokio::time::advance(DEFAULT_TTL.checked_sub(Duration::from_secs(1)).unwrap()).await;
        assert_eq!(
            human.status(&waiting.request).unwrap().state,
            RequestState::Pending
        );

        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(
            model.status(&waiting.request).unwrap().state,
            RequestState::Expired
        );
        assert!(matches!(
            human.pending(&waiting.request),
            Err(ToolError::Expired)
        ));
        assert_eq!(
            human.status(&applying.request).unwrap().state,
            RequestState::Applying {
                via: ApprovalVia::AppSheet
            },
            "a write that started has no deadline"
        );
        // An expired change can be asked for again: a new request.
        assert_ne!(model.file(filed(3, "a")).unwrap().request, waiting.request);
    }

    /// The count is bounded across handles, and a final request makes room as in memory.
    #[test]
    fn the_directory_cap_holds_across_handles() {
        let dir = Dir::new();
        let (a, b) = (dir.queue(), dir.queue());
        let mut ids = Vec::new();
        for n in 0..MAX_REQUESTS {
            let q = if n % 2 == 0 { &a } else { &b };
            ids.push(q.file(filed(1, &format!("i{n}"))).unwrap().request);
        }
        assert!(matches!(
            a.file(filed(2, "more")),
            Err(ToolError::TooMany { .. })
        ));
        assert!(matches!(
            b.file(filed(3, "more")),
            Err(ToolError::TooMany { .. })
        ));
        a.step(&ids[0], QueueEvent::Deny).unwrap();
        b.file(filed(4, "more")).unwrap();
        assert!(a.status(&ids[0]).is_none(), "the final one made room");
        let files = dir.names().iter().filter(|n| n.contains(".json")).count();
        assert_eq!(
            files, MAX_REQUESTS,
            "the directory holds the cap and no more"
        );
    }

    /// Many processes filing at once lose nothing: the lock orders them.
    #[test]
    fn concurrent_filings_are_all_kept() {
        let dir = Dir::new();
        drop(dir.queue());
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let q = dir.queue();
                std::thread::spawn(move || q.file(filed(n, &format!("i{n}"))).unwrap().request)
            })
            .collect();
        let ids: std::collections::BTreeSet<_> =
            threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(ids.len(), 8);
        let listed: std::collections::BTreeSet<_> =
            dir.queue().list().into_iter().map(|r| r.request).collect();
        assert_eq!(listed, ids);
    }

    /// The directory holds requests and a lock, no UDID, no temp file after a write, and (Unix)
    /// private modes. A damaged or foreign file is removed, a stray temp file too, and neither
    /// wedges the queue.
    #[test]
    fn the_directory_is_private_tidy_and_self_cleaning() {
        let dir = Dir::new();
        let q = dir.queue();
        let r = q.file(filed(1, "a")).unwrap();
        assert_eq!(
            dir.names(),
            vec![".lock".to_owned(), format!("{}.json", r.request.0)]
        );
        let text = std::fs::read_to_string(dir.0.join(format!("{}.json", r.request.0))).unwrap();
        assert!(!text.contains("00008110"), "no UDID on disk: {text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode =
                |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir.0), 0o700);
            assert_eq!(mode(&dir.0.join(format!("{}.json", r.request.0))), 0o600);
        }

        let junk = dir.0.join("r-00000000000000aa.json");
        std::fs::write(&junk, b"{not json").unwrap();
        let wrong_version = dir.0.join("r-00000000000000bb.json");
        std::fs::write(&wrong_version, br#"{"version":9}"#).unwrap();
        let stray = dir.0.join(".req-1-1.tmp");
        std::fs::write(&stray, b"half").unwrap();
        let foreign = dir.0.join("notes.txt");
        std::fs::write(&foreign, b"mine").unwrap();
        assert_eq!(q.list().len(), 1, "junk is not a request");
        assert!(!junk.exists() && !wrong_version.exists() && !stray.exists());
        assert!(foreign.exists(), "a file that is not ours stays");
        assert!(q.status(&r.request).is_some());
    }

    /// A request id from a model never reaches a path: only ids found by listing do.
    #[test]
    fn a_model_given_id_cannot_name_a_path() {
        let dir = Dir::new();
        let q = dir.queue();
        let outside = dir.0.parent().unwrap().join("tidy-outside-probe.json");
        for evil in [
            "../tidy-outside-probe",
            "..",
            "/etc/passwd",
            "r-0/../../x",
            "",
        ] {
            assert!(q.status(&RequestId(evil.to_owned())).is_none());
            assert!(matches!(
                q.step(&RequestId(evil.to_owned()), QueueEvent::Deny),
                Err(ToolError::NoSuchRequest)
            ));
        }
        assert!(!outside.exists());
    }

    #[test]
    fn request_ids_are_apply_ids() {
        let id = new_request_id();
        assert!(crate::ApplyId::parse(&id.0).is_ok(), "{}", id.0);
        assert_ne!(new_request_id(), id);
    }
}
