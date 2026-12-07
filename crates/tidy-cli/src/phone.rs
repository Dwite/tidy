//! The Demo phone: the fake SpringBoard of `tidy-sim` behind core's `Device` port and the
//! engine's `WriteDevice` port.
//!
//! The sim imports nothing from core. This file connects them: the sim's bytes go to core's
//! decoders, and every answer is recorded in the phone's [`Looks`], as a real device does.
//!
//! Each CLI call is its own process, so the Demo phone must outlive one. It is its seed plus
//! the writes sent to it: [`SimPhone::open`] replays a log of them, in order, over the seed. The
//! sim is deterministic, so the replay gives the state the last process left. The log is the
//! phone: a step counts only once its file is durable (synced, published by rename, the directory
//! synced). Should the file fail, the sim goes back to the state before the step, so this process
//! never shows a state the next one does not replay. The data is synthetic (P40), so the files
//! need no private mode.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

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

/// The files that hold the Demo phone's history.
struct Log {
    dir: PathBuf,
    next: Mutex<u64>,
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

    /// Write one step durably. `Ok` once the step's file is published and synced; on `Err` no
    /// file of the step is left, so a replay never sees it.
    fn append(&self, step: Step, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write as _;
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        std::fs::create_dir_all(&self.dir)?;
        let name = format!("{:08}.{}", *next, step.extension());
        let temp = self.dir.join(format!("{name}.tmp"));
        let path = self.dir.join(name);
        let written = std::fs::File::create(&temp).and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_all()
        });
        if let Err(e) = written.and_then(|()| std::fs::rename(&temp, &path)) {
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
        // Windows has no directory sync: there the rename is the last step.
        #[cfg(unix)]
        if let Err(e) = sync_dir(&self.dir) {
            // Published but maybe not durable: take it back, so the step is not taken. Should the
            // file not go, it stays published, and the step counts.
            if std::fs::remove_file(&path).is_ok() {
                return Err(e);
            }
        }
        *next += 1;
        Ok(())
    }
}

/// The seed phone with the history in `dir` replayed over it, and how many steps that was.
fn replay(dir: &Path) -> Result<(SimSession<NoFaults>, usize), DemoError> {
    let mut sim = SimSession::clean(seed());
    let entries = Log::entries(dir)?;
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
    Ok((sim, entries.len()))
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
    /// Take up the steps other processes add to the log before each read.
    follow: bool,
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

    /// The Demo phone kept in `dir`: its seed, with the history in `dir` replayed over it.
    pub fn open(dir: &Path) -> Result<Self, DemoError> {
        let (sim, steps) = replay(dir)?;
        let log = Log {
            dir: dir.to_owned(),
            next: Mutex::new(steps as u64 + 1),
        };
        Ok(Self::with_session(sim, Some(log)))
    }

    /// The Demo phone kept in `dir`, as [`SimPhone::open`] gives it, that follows the history:
    /// before each read it takes up the steps another process added to `dir` since. A server
    /// that lives across another process's writes (`tidy mcp`) needs it; a command that ends
    /// after one step does not.
    pub fn open_following(dir: &Path) -> Result<Self, DemoError> {
        let mut phone = Self::open(dir)?;
        phone.follow = true;
        Ok(phone)
    }

    /// Replay the history again when it grew or shrank since this phone last looked. A
    /// [`SimPhone::open_following`] phone does this before each read.
    fn refresh(&self) -> Result<(), DemoError> {
        let Some(log) = self.log.as_ref().filter(|_| self.follow) else {
            return Ok(());
        };
        let mut sim = self.sim();
        let mut next = log.next.lock().unwrap_or_else(PoisonError::into_inner);
        if Log::entries(&log.dir)?.len() as u64 + 1 == *next {
            return Ok(());
        }
        let (fresh, steps) = replay(&log.dir)?;
        *sim = fresh;
        *next = steps as u64 + 1;
        // The phone changed behind any earlier look: no proof of what it held stays good.
        self.looks.saw_other();
        Ok(())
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
            follow: false,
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
        self.refresh().map_err(transport)?;
        let mut sim = self.sim();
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
