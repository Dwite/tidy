//! The directory store of the approval queue: one file per request, so a model process (MCP)
//! and a human process (`tidy approve`) share it.
//!
//! - `<dir>/<id>.json`: one request, as [`Stored`]. It holds the phone by a SHA-256 of its UDID
//!   (no UDID on disk), the base's content digest, the grid's digest, the proposal with its
//!   ops and change lines, the state and its deadline. No part is process-local: a draft digest
//!   is not stored, so the approving process plans again on its own read.
//! - `<dir>/.lock`: an OS advisory lock. Every call of every process holds it from the load to
//!   the last write, so two processes never interleave a filing and an approval. The OS drops it
//!   when the process dies.
//! - Every write is a new temp file, synced, then renamed over the name, and the directory is
//!   synced (Unix). A reader never sees half a file.
//!
//! Bounds: at most [`MAX_REQUESTS`] requests are kept (`ApprovalQueue::file` enforces it), a
//! file larger than any request is not ours, and a load reads at most `4 * MAX_REQUESTS`
//! entries. A file that does not parse, or whose name is not a request id, is junk: it is
//! removed under the lock, so a damaged file cannot wedge the queue. On Unix the directory is
//! `0700` and every file `0600`.
//!
//! The store takes no side: the model side and the human side open the same directory with the
//! same code. What each may do with a request is decided above (`pub(crate)` transitions that
//! only `HumanTools` calls), not here.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tidy_core::{ContentDigest, GridDigest};

use super::error::ToolError;
use super::queue::{MAX_REQUESTS, Request, State};
use super::view::{EditOp, ProposalView, RequestId, RequestState};
use crate::files::{private_dirs, private_options, read_capped, temp_name};
use crate::store::StoreError;

/// A load reads no more entries than this.
const MAX_ENTRIES: usize = 4 * MAX_REQUESTS;

/// The file format's version. A file of another version is junk.
const VERSION: u32 = 1;

/// A request on disk.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    seq: u64,
    /// SHA-256 of the phone's UDID ([`phone_key`]).
    phone: String,
    /// The base's content digest, 64 hex digits.
    base: String,
    /// The grid's digest, 64 hex digits.
    grid: String,
    proposal: ProposalView,
    state: RequestState,
    deadline: u64,
}

/// What names a phone in a request file: a hash of its UDID, so no file holds the UDID. Equal for
/// any case of one UDID, as [`Udid::same_device`](tidy_core::Udid::same_device) is.
pub(super) fn phone_key(udid: &tidy_core::Udid) -> String {
    let mut h = Sha256::new();
    h.update(b"tidy-request-phone-1\0");
    h.update(udid.as_str().to_ascii_lowercase().as_bytes());
    h.finalize().iter().fold(String::new(), |mut s, b| {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Milliseconds since the Unix epoch by the wall clock. `0` when the clock is before it.
pub(super) fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn io_err(e: &io::Error) -> ToolError {
    ToolError::store(&StoreError::Io(e.kind()))
}

fn store_err(e: &StoreError) -> ToolError {
    ToolError::store(e)
}

/// `r-` and 16 lowercase hex digits: the shape `new_request_id` makes. Nothing else names a
/// request file.
fn valid_id(name: &str) -> bool {
    name.strip_prefix("r-")
        .is_some_and(|h| h.len() == 16 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// The queue's directory. See the module docs.
pub(super) struct DirStore {
    dir: PathBuf,
}

impl DirStore {
    pub(super) fn open(dir: PathBuf) -> Result<Self, ToolError> {
        let dir = std::path::absolute(dir).map_err(|e| io_err(&e))?;
        private_dirs(&dir).map_err(|e| io_err(&e))?;
        Ok(Self { dir })
    }

    /// Run `run` on the state of the directory, alone, and write back what it changed.
    pub(super) fn with<R>(&self, run: impl FnOnce(&mut State) -> R) -> Result<R, ToolError> {
        // Dropping the file releases the lock.
        let _lock = self.lock()?;
        let (mut state, loaded) = self.load()?;
        let out = run(&mut state);
        self.persist(&state, &loaded)?;
        Ok(out)
    }

    fn lock(&self) -> Result<File, ToolError> {
        private_dirs(&self.dir).map_err(|e| io_err(&e))?;
        let f = private_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(".lock"))
            .map_err(|e| io_err(&e))?;
        f.lock().map_err(|e| io_err(&e))?;
        Ok(f)
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Every request in the directory, and each file's bytes (to see later what changed).
    /// Junk and the temp files of a dead process are removed.
    fn load(&self) -> Result<(State, BTreeMap<RequestId, Vec<u8>>), ToolError> {
        let mut state = State::default();
        let mut loaded = BTreeMap::new();
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((state, loaded)),
            Err(e) => return Err(io_err(&e)),
        };
        for entry in entries.take(MAX_ENTRIES) {
            let entry = entry.map_err(|e| io_err(&e))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name == ".lock" {
                continue;
            }
            // Under the lock no call is mid-write, so a temp file belongs to a dead process.
            if name.starts_with(".req-") {
                let _ = std::fs::remove_file(entry.path());
                continue;
            }
            let Some(id) = name.strip_suffix(".json").filter(|id| valid_id(id)) else {
                continue;
            };
            let path = entry.path();
            let bytes = match read_capped(&path) {
                Ok(Some(b)) => b,
                Ok(None) => continue,
                Err(StoreError::TooLarge) => {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                Err(e) => return Err(store_err(&e)),
            };
            let Some(request) = parse(&bytes) else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            let id = RequestId(id.to_owned());
            state.next_seq = state.next_seq.max(request.seq.saturating_add(1));
            state.requests.insert(id.clone(), request);
            loaded.insert(id, bytes);
        }
        Ok((state, loaded))
    }

    /// Write every request that is new or changed since `loaded`, remove every one that is gone.
    fn persist(
        &self,
        state: &State,
        loaded: &BTreeMap<RequestId, Vec<u8>>,
    ) -> Result<(), ToolError> {
        let mut changed = false;
        for (id, r) in &state.requests {
            let bytes = serde_json::to_vec(&stored(r))
                .map_err(|_| ToolError::store(&StoreError::TooLarge))?;
            if loaded.get(id) == Some(&bytes) {
                continue;
            }
            self.write(id, &bytes)?;
            changed = true;
        }
        for id in loaded.keys().filter(|id| !state.requests.contains_key(*id)) {
            match std::fs::remove_file(self.path(&id.0)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_err(&e)),
                _ => changed = true,
            }
        }
        #[cfg(unix)]
        if changed {
            crate::files::sync_dir(&self.dir).map_err(|e| io_err(&e))?;
        }
        #[cfg(not(unix))]
        let _ = changed;
        Ok(())
    }

    /// A new temp file, synced, renamed over `<id>.json`.
    fn write(&self, id: &RequestId, bytes: &[u8]) -> Result<(), ToolError> {
        let tmp = self.dir.join(temp_name("req"));
        let done = (|| -> io::Result<()> {
            let mut f = private_options().write(true).create_new(true).open(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, self.path(&id.0))
        })();
        if let Err(e) = done {
            let _ = std::fs::remove_file(&tmp);
            return Err(io_err(&e));
        }
        Ok(())
    }
}

fn stored(r: &Request) -> Stored {
    Stored {
        version: VERSION,
        seq: r.seq,
        phone: r.phone.clone(),
        base: r.base.to_hex(),
        grid: r.grid.to_hex(),
        proposal: r.proposal.clone(),
        state: r.state.clone(),
        deadline: r.deadline,
    }
}

/// A request from a file's bytes, `None` for anything that is not one tidy wrote.
fn parse(bytes: &[u8]) -> Option<Request> {
    let s: Stored = serde_json::from_slice(bytes).ok()?;
    if s.version != VERSION || s.phone.len() != 64 {
        return None;
    }
    let ops: Vec<EditOp> = s.proposal.ops.clone();
    Some(Request {
        phone: s.phone,
        base: ContentDigest::from_hex(&s.base)?,
        grid: GridDigest::from_hex(&s.grid)?,
        ops,
        proposal: s.proposal,
        state: s.state,
        deadline: s.deadline,
        seq: s.seq,
    })
}
