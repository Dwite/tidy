//! The Demo phone: the fake SpringBoard of `tidy-sim` behind core's `Device` port and the
//! engine's `WriteDevice` port.
//!
//! The sim imports nothing from core. This file connects them: the sim's bytes go to core's
//! decoders, and every answer is recorded in the phone's [`Looks`], as a real device does.
//!
//! Each CLI call is its own process, so the Demo phone must outlive one. It is its seed plus
//! the writes sent to it: [`SimPhone::open`] replays a log of them, in order, over the seed. The
//! sim is deterministic, so the replay gives the state the last process left. The log is the
//! phone: a step counts only once its file is durable (synced, published under a name no other
//! step holds, the directory synced). Should the file fail, the sim goes back to the state before
//! the step, so this process never shows a state the next one does not replay.
//!
//! Another process may add a step while this one runs (`tidy approve` while `tidy mcp` serves,
//! or two `tidy approve` runs). So the phone takes up the log before each read, and refuses a
//! send when the log changed since its last look: the send would go over a state the person did
//! not see. Two processes that send at once both name step `n`; the name is published only when
//! no file holds it, so one of them fails as not sent and no step is ever replaced. The data is
//! synthetic (P40), so the files need no private mode.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use tidy_core::{
    BundleId, Detail, Device, DeviceError, DeviceInfo, Looks, PngBytes, RawInventory, RawMessage,
    RawMetrics, RawReply, Transport, Udid,
};
use tidy_engine::{SendError, WriteDevice};
use tidy_sim::fixture::add_app_predictions_if;
use tidy_sim::{LookupOptions, NoFaults, Quirks, SimDevice, SimSession};

/// What the Demo phone is called in messages.
pub const DEMO_NAME: &str = "Demo iPhone";

/// Why the Demo phone could not start.
#[derive(Debug, thiserror::Error)]
pub enum DemoError {
    #[error("the Demo phone's files cannot be used: {0}")]
    Io(#[from] io::Error),
    #[error("the Demo phone's log does not replay; run `tidy demo reset`")]
    Replay,
}

/// One step of the Demo phone's history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// A `setIconState` the phone took.
    Send,
    /// Two icons of page 1 swapped places, as a person holding the phone would do it.
    Glitch,
}

impl Step {
    fn extension(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Glitch => "glitch",
        }
    }

    fn of(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()? {
            "send" => Some(Self::Send),
            "glitch" => Some(Self::Glitch),
            _ => None,
        }
    }
}

/// What the log held when this process last looked: how many steps, and the newest step's
/// file (name, size, time of change). Another process's step, or a history rewritten to the same
/// number of steps, gives another mark.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mark {
    steps: u64,
    last: Option<(PathBuf, u64, Option<SystemTime>)>,
}

impl Mark {
    fn of(entries: &[(PathBuf, Step)]) -> io::Result<Self> {
        let last = match entries.last() {
            Some((path, _)) => {
                let meta = std::fs::metadata(path)?;
                Some((path.clone(), meta.len(), meta.modified().ok()))
            }
            None => None,
        };
        Ok(Self {
            steps: entries.len() as u64,
            last,
        })
    }
}

/// The files that hold the Demo phone's history.
struct Log {
    dir: PathBuf,
    /// The log as this process last saw it, its own steps included.
    mark: Mutex<Mark>,
}

impl Log {
    fn entries(dir: &Path) -> io::Result<Vec<(PathBuf, Step)>> {
        let mut found = Vec::new();
        let read = match std::fs::read_dir(dir) {
            Ok(r) => r,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(found),
            Err(e) => return Err(e),
        };
        for entry in read {
            let path = entry?.path();
            if let Some(step) = Step::of(&path) {
                found.push((path, step));
            }
        }
        // Names are zero-padded counters, so the name order is the order of the steps.
        found.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(found)
    }

    fn mark(&self) -> MutexGuard<'_, Mark> {
        self.mark.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Write one step durably, as the step after the last one this process saw. `Ok` once the
    /// step's file is published and synced; on `Err` no file of the step is left, so a replay
    /// never sees it. A step of that number that another process published first is never
    /// replaced: the append fails with [`io::ErrorKind::AlreadyExists`].
    fn append(&self, step: Step, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write as _;
        let mut mark = self.mark();
        std::fs::create_dir_all(&self.dir)?;
        let steps = mark.steps + 1;
        let name = format!("{steps:08}.{}", step.extension());
        // The process id keeps two processes from writing one temporary file.
        let temp = self.dir.join(format!("{name}.{}.tmp", std::process::id()));
        let path = self.dir.join(name);
        let written = std::fs::File::create(&temp).and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_all()?;
            f.metadata()
        });
        // A hard link publishes the synced file only under a name no file holds; a rename would
        // replace another process's step.
        let published = written.and_then(|meta| std::fs::hard_link(&temp, &path).map(|()| meta));
        let _ = std::fs::remove_file(&temp);
        let meta = published?;
        // Windows has no directory sync: there the rename is the last step.
        #[cfg(unix)]
        if let Err(e) = sync_dir(&self.dir) {
            // Published but maybe not durable: take it back, so the step is not taken. Should the
            // file not go, it stays published, and the step counts.
            if std::fs::remove_file(&path).is_ok() {
                return Err(e);
            }
        }
        *mark = Mark {
            steps,
            last: Some((path, meta.len(), meta.modified().ok())),
        };
        Ok(())
    }
}

/// The seed phone with the history in `dir` replayed over it, and the log it replayed.
fn replay(dir: &Path) -> Result<(SimSession<NoFaults>, Mark), DemoError> {
    let mut sim = SimSession::clean(seed());
    let entries = Log::entries(dir)?;
    // Marked before the files are read: a step that changes meanwhile gives another mark, and the
    // next look replays again.
    let mark = Mark::of(&entries)?;
    for (path, step) in &entries {
        match step {
            Step::Send => {
                let framed = std::fs::read(path)?;
                let conn = sim.connect().map_err(|_| DemoError::Replay)?;
                let sent = sim.set_icon_state(conn, &framed);
                sim.close(conn);
                sent.map_err(|_| DemoError::Replay)?;
            }
            Step::Glitch => swap_first_two(sim.device_mut()),
        }
    }
    Ok((sim, mark))
}

/// Make a rename in `dir` durable.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

/// The Demo phone. In memory, plus an optional log directory that keeps it between processes.
pub struct SimPhone {
    sim: Mutex<SimSession<NoFaults>>,
    info: DeviceInfo,
    looks: Looks,
    log: Option<Log>,
    /// The next send is followed by a change of the phone's own state (see [`Step::Glitch`]).
    glitch: AtomicBool,
}

fn transport(e: impl std::fmt::Display) -> DeviceError {
    DeviceError::Transport(Detail::new(e.to_string()))
}

/// The seed phone: iOS 27.2 profile, the synthetic Demo layout, no faults.
fn seed() -> SimDevice {
    let quirks = Quirks::ios27_2();
    let mut state = crate::seed::seed();
    add_app_predictions_if(&mut state, &quirks);
    SimDevice::new(state, quirks)
}

/// Two icons of page 1 change places: the phone holds a state tidy did not write.
fn swap_first_two(dev: &mut SimDevice) {
    if let Some(page) = dev.state_mut().pages.get_mut(0)
        && page.slots.len() >= 2
    {
        page.slots.swap(0, 1);
        let (a, b) = (page.slots[0].cell, page.slots[1].cell);
        page.slots[0].cell = b;
        page.slots[1].cell = a;
    }
}

impl SimPhone {
    /// The seed phone, kept nowhere: it forgets everything when the process ends.
    #[must_use]
    pub fn in_memory() -> Self {
        Self::with(seed(), None)
    }

    /// The Demo phone kept in `dir`: its seed, with the history in `dir` replayed over it. It
    /// follows the history: before each read it takes up the steps another process added to
    /// `dir` since, and it refuses a send over a history that changed since its last look.
    pub fn open(dir: &Path) -> Result<Self, DemoError> {
        let (sim, mark) = replay(dir)?;
        let log = Log {
            dir: dir.to_owned(),
            mark: Mutex::new(mark),
        };
        Ok(Self::with_session(sim, Some(log)))
    }

    /// Replay the history into `sim` when it changed since this phone last looked. `Ok(true)`
    /// when it did. The caller holds `sim`.
    fn take_up(&self, sim: &mut SimSession<NoFaults>) -> Result<bool, DemoError> {
        let Some(log) = &self.log else {
            return Ok(false);
        };
        let mut mark = log.mark();
        if Mark::of(&Log::entries(&log.dir)?)? == *mark {
            return Ok(false);
        }
        // The phone changed behind any earlier look, or may have: no proof of what it held
        // stays good.
        self.looks.saw_other();
        let (fresh, now) = replay(&log.dir)?;
        *sim = fresh;
        *mark = now;
        Ok(true)
    }

    /// How many steps the history in `dir` holds.
    pub fn history(dir: &Path) -> io::Result<usize> {
        Ok(Log::entries(dir)?.len())
    }

    /// Forget the history kept in `dir`: the next [`SimPhone::open`] gives the seed.
    pub fn forget(dir: &Path) -> io::Result<()> {
        for (path, _) in Log::entries(dir)? {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }

    fn with(dev: SimDevice, log: Option<Log>) -> Self {
        Self::with_session(SimSession::clean(dev), log)
    }

    fn with_session(sim: SimSession<NoFaults>, log: Option<Log>) -> Self {
        let udid = Udid::parse(sim.device().udid()).expect("the sim UDID parses");
        Self {
            sim: Mutex::new(sim),
            info: DeviceInfo {
                udid,
                transport: Transport::Usb,
            },
            looks: Looks::new(),
            log,
            glitch: AtomicBool::new(false),
        }
    }

    /// After the next write, change the phone's own state: a write that ends in a state tidy did
    /// not write, which a Restore may then undo. For the Demo only.
    pub fn glitch_after_next_send(&self) {
        self.glitch.store(true, Ordering::SeqCst);
    }

    /// `setIconState` commands that reached the phone in this process.
    #[must_use]
    pub fn sends(&self) -> usize {
        self.sim().sends()
    }

    /// The phone's state as the sim holds it: item ids by page, in order. Independent of core.
    #[must_use]
    pub fn page_ids(&self) -> Vec<Vec<String>> {
        self.sim().device().state().page_ids()
    }

    fn sim(&self) -> MutexGuard<'_, SimSession<NoFaults>> {
        self.sim.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read<T>(
        &self,
        run: impl FnOnce(
            &mut SimSession<NoFaults>,
            tidy_sim::ConnId,
        ) -> Result<T, tidy_sim::SessionError>,
    ) -> Result<T, DeviceError> {
        let mut sim = self.sim();
        self.take_up(&mut sim).map_err(transport)?;
        let conn = sim.connect().map_err(transport)?;
        let got = run(&mut sim, conn);
        sim.close(conn);
        got.map_err(transport)
    }
}

impl Device for SimPhone {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn looks(&self) -> &Looks {
        &self.looks
    }

    async fn identify(&self) -> Result<Udid, DeviceError> {
        self.looks.saw_other();
        let u = self.sim().identify().map_err(transport)?;
        Udid::parse(&u).map_err(|_| DeviceError::Protocol("bad udid"))
    }

    async fn read_icon_state(&self) -> Result<RawReply, DeviceError> {
        let got = self.read(SimSession::get_icon_state).and_then(|b| {
            RawReply::parse(Bytes::from(b)).map_err(|_| DeviceError::Protocol("not a plist"))
        });
        match &got {
            Ok(reply) => self.looks.saw(reply),
            Err(_) => self.looks.saw_other(),
        }
        got
    }

    async fn read_inventory(&self) -> Result<RawInventory, DeviceError> {
        self.looks.saw_other();
        let bytes = self.read(|s, c| s.lookup(c, &LookupOptions::for_write()))?;
        let m = RawMessage::parse(Bytes::from(bytes))
            .map_err(|_| DeviceError::Protocol("not a plist"))?;
        RawInventory::new(m.clone(), &m).map_err(DeviceError::Inventory)
    }

    async fn read_metrics(&self) -> Result<RawMetrics, DeviceError> {
        self.looks.saw_other();
        let bytes = self.read(SimSession::metrics)?;
        let r = RawReply::parse(Bytes::from(bytes))
            .map_err(|_| DeviceError::Protocol("not a plist"))?;
        Ok(RawMetrics::new(r))
    }

    async fn icon_png(&self, _id: &BundleId) -> Result<Option<PngBytes>, DeviceError> {
        Ok(None)
    }

    async fn wallpaper_png(&self) -> Result<Option<PngBytes>, DeviceError> {
        Ok(None)
    }
}

impl WriteDevice for SimPhone {
    async fn send_icon_state(
        &self,
        framed: &Bytes,
        _reply_wait: Duration,
    ) -> Result<Option<Bytes>, SendError> {
        let mut sim = self.sim();
        // Another process wrote since this one last looked: what it would send goes over a state
        // the person did not see. The runner reads again; nothing goes out.
        match self.take_up(&mut sim) {
            Ok(false) => {}
            Ok(true) => {
                return Err(SendError::NotSent(transport(
                    "another process changed the Demo phone since tidy read it",
                )));
            }
            Err(e) => return Err(SendError::NotSent(transport(e))),
        }
        let conn = sim
            .connect()
            .map_err(|e| SendError::NotSent(transport(e)))?;
        self.looks.saw_other();
        let before = sim.device().clone();
        if let Err(e) = sim.set_icon_state(conn, framed) {
            sim.close(conn);
            return Err(SendError::Uncertain(transport(e)));
        }
        // The log is the phone: a step it does not hold did not happen. A send it cannot keep
        // goes back, and nothing reached the phone.
        if let Some(log) = &self.log
            && let Err(e) = log.append(Step::Send, framed)
        {
            *sim.device_mut() = before;
            sim.close(conn);
            return Err(SendError::NotSent(transport(e)));
        }
        if self.glitch.swap(false, Ordering::SeqCst) {
            let sent = sim.device().clone();
            swap_first_two(sim.device_mut());
            // A glitch the log cannot keep does not happen: the send stands alone.
            if let Some(log) = &self.log
                && log.append(Step::Glitch, b"").is_err()
            {
                *sim.device_mut() = sent;
            }
        }
        let reply = sim.wait_reply(conn, 3);
        sim.close(conn);
        match reply {
            Ok(r) => Ok(r.map(Bytes::from)),
            Err(e) => Err(SendError::Uncertain(transport(e))),
        }
    }

    async fn reopen(&self) -> Result<Udid, DeviceError> {
        self.looks.saw_other();
        let u = self.sim().reopen().map_err(transport)?;
        Udid::parse(&u).map_err(|_| DeviceError::Protocol("bad udid"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch log directory that goes away with the value.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("tidy-phone-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn log_of(phone: &SimPhone) -> &Log {
        phone.log.as_ref().expect("a kept phone")
    }

    /// Two processes that both saw step 0 both write step 1: the second fails, and the first's
    /// step stays as it was written.
    #[test]
    fn a_step_another_process_published_is_never_replaced() {
        let dir = Dir::new("collide");
        let (a, b) = (
            SimPhone::open(&dir.0).unwrap(),
            SimPhone::open(&dir.0).unwrap(),
        );
        log_of(&a).append(Step::Send, b"first").unwrap();
        let second = log_of(&b).append(Step::Send, b"second");
        assert_eq!(
            second.map_err(|e| e.kind()),
            Err(io::ErrorKind::AlreadyExists)
        );
        let entries = Log::entries(&dir.0).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(std::fs::read(&entries[0].0).unwrap(), b"first");
        let names: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1, "no temporary file stays: {names:?}");
    }

    /// A phone that did not see another process's step sends nothing over it, and takes it up.
    #[test]
    fn a_send_over_a_log_another_process_changed_is_not_sent() {
        let dir = Dir::new("stale-send");
        let (a, b) = (
            SimPhone::open(&dir.0).unwrap(),
            SimPhone::open(&dir.0).unwrap(),
        );
        log_of(&a).append(Step::Glitch, b"").unwrap();
        let sent = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(b.send_icon_state(&Bytes::from_static(b"anything"), Duration::ZERO));
        assert!(matches!(sent, Err(SendError::NotSent(_))), "{sent:?}");
        assert_eq!(b.sends(), 0);
        assert_eq!(SimPhone::history(&dir.0).unwrap(), 1);
        let mut glitched = seed();
        swap_first_two(&mut glitched);
        assert_eq!(
            b.page_ids(),
            glitched.state().page_ids(),
            "b took up a's step"
        );
    }

    /// A history rewritten to the same number of steps is a change too; the phone's own steps
    /// are not.
    #[test]
    fn a_history_rewritten_at_the_same_length_is_taken_up() {
        let dir = Dir::new("rewrite");
        let a = SimPhone::open(&dir.0).unwrap();
        log_of(&a).append(Step::Glitch, b"").unwrap();
        assert!(
            !a.take_up(&mut a.sim()).unwrap(),
            "its own step is no change"
        );

        SimPhone::forget(&dir.0).unwrap();
        let b = SimPhone::open(&dir.0).unwrap();
        log_of(&b).append(Step::Glitch, b"another").unwrap();
        assert_eq!(SimPhone::history(&dir.0).unwrap(), 1);
        assert!(a.take_up(&mut a.sim()).unwrap(), "a rewrite at one step");
        assert!(!a.take_up(&mut a.sim()).unwrap());
    }
}
