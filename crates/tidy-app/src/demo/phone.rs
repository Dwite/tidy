//! The Demo phone: the fake SpringBoard of `tidy-sim` behind core's `Device` port and the
//! engine's `WriteDevice` port.
//!
//! The sim imports nothing from core. This file connects them: the sim's bytes go to core's
//! decoders, and every answer is recorded in the phone's [`Looks`], as a real device does.

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use tidy_core::{
    BundleId, Detail, Device, DeviceError, DeviceInfo, Grid, Looks, PhoneRead, PngBytes,
    RawInventory, RawMessage, RawMetrics, RawReply, Transport, Udid, Written,
};
use tidy_engine::{SendError, WriteDevice};
use tidy_sim::fixture::add_app_predictions_if;
use tidy_sim::{LookupOptions, NoFaults, Quirks, SbState, SimDevice, SimSession};

use super::parts::{Unwritten, changed};

/// What the Demo phone is called in the device picker. Real phones have no name in `tidy-core`
/// (it is personal data): the picker shows what discovery gives it.
pub const DEMO_NAME: &str = "Demo iPhone";

/// A change to the phone's own state, made right after a send: another writer, or a SpringBoard
/// side effect. Tests and demos use it to make a write end in a state tidy did not write.
type Interference = Box<dyn FnOnce(&mut SimDevice) + Send>;

#[derive(Default)]
struct Script {
    /// Runs once, right after the next send applied.
    after_send: Option<Interference>,
    /// The next send never lands: the phone keeps its state and the link reports an unknown outcome.
    lose_next_send: bool,
    /// The next send lands, then the Home Screen stops answering until [`DemoPhone::speak_again`].
    silent_after_send: bool,
    /// Reads of the Home Screen fail.
    silent: bool,
    /// Runs once, right after this many more Home Screen reads answered.
    after_reads: Option<(usize, Interference)>,
    /// Armed by the next send as `after_reads`.
    after_send_reads: Option<(usize, Interference)>,
    /// After the next send, this read of the Home Screen (counting from 1) fails, once.
    fail_read_after_send: Option<usize>,
    /// Armed by a send: reads left before the one that fails.
    fail_in: Option<usize>,
}

/// One `setIconState` that reached the phone: the state it went over, the state it left before
/// any scripted change, and what it changed of the phone's whole state, read or not. For tests
/// that check what a send was bound to and what it wrote unseen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendRecord {
    pub over: PhoneRead,
    pub left: PhoneRead,
    /// The parts of the phone the send changed ([`super::parts::changed`]).
    pub changed: BTreeSet<Written>,
    /// Fields of the phone the send changed that no part covers. Empty unless a send changes
    /// something it is not meant to.
    pub unwritten: BTreeSet<Unwritten>,
}

/// The Demo phone. No file, no network, no real phone.
pub struct DemoPhone {
    sim: Mutex<SimSession<NoFaults>>,
    info: DeviceInfo,
    looks: Looks,
    script: Mutex<Script>,
    sent: Mutex<Vec<SendRecord>>,
}

/// The state the sim holds now, as a read would show it. No read is recorded.
fn state_of(dev: &tidy_sim::SimDevice) -> PhoneRead {
    let reply = RawReply::parse(Bytes::from(dev.peek_icon_state())).expect("the sim's plist");
    let metrics = RawReply::parse(Bytes::from(dev.metrics())).expect("the sim's metrics");
    let grid = Grid::from_metrics(&RawMetrics::new(metrics)).expect("the sim's grid");
    PhoneRead::of(&reply, &grid)
}

fn transport(e: impl std::fmt::Display) -> DeviceError {
    DeviceError::Transport(Detail::new(e.to_string()))
}

impl DemoPhone {
    /// The phone with the seed layout and the iOS 27.2 profile.
    #[must_use]
    pub fn new() -> Self {
        let quirks = Quirks::ios27_2();
        let mut state = super::seed();
        add_app_predictions_if(&mut state, &quirks);
        Self::with_state(state, quirks)
    }

    /// A phone holding `state`.
    ///
    /// # Panics
    /// When `state` has a UDID `Udid::parse` refuses. The sim's UDIDs are of the fake pattern.
    #[must_use]
    pub fn with_state(state: SbState, quirks: Quirks) -> Self {
        let dev = SimDevice::new(state, quirks);
        let udid = Udid::parse(dev.udid()).expect("the sim UDID parses");
        Self {
            sim: Mutex::new(SimSession::clean(dev)),
            info: DeviceInfo {
                udid,
                transport: Transport::Usb,
            },
            looks: Looks::new(),
            script: Mutex::new(Script::default()),
            sent: Mutex::new(Vec::new()),
        }
    }

    /// What the phone shows now, content and grid. No read is recorded.
    #[must_use]
    pub fn observe(&self) -> PhoneRead {
        state_of(self.sim().device())
    }

    /// Every `setIconState` that reached the phone, oldest first.
    #[must_use]
    pub fn sent(&self) -> Vec<SendRecord> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn sim(&self) -> MutexGuard<'_, SimSession<NoFaults>> {
        self.sim.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn script(&self) -> MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `change` on the phone's state once, right after the next send applied.
    pub fn interfere_after_send(&self, change: impl FnOnce(&mut SimDevice) + Send + 'static) {
        self.script().after_send = Some(Box::new(change));
    }

    /// Change the phone's state now, as a person holding the phone would.
    pub fn edit(&self, change: impl FnOnce(&mut SimDevice)) {
        change(self.sim().device_mut());
    }

    /// Run `change` on the phone's state once, right after `reads` more Home Screen reads
    /// answered: the phone changes between one read and the next.
    pub fn interfere_after_reads(
        &self,
        reads: usize,
        change: impl FnOnce(&mut SimDevice) + Send + 'static,
    ) {
        self.script().after_reads = Some((reads, Box::new(change)));
    }

    /// As [`DemoPhone::interfere_after_reads`], counting the reads from the next send.
    pub fn interfere_after_send_reads(
        &self,
        reads: usize,
        change: impl FnOnce(&mut SimDevice) + Send + 'static,
    ) {
        self.script().after_send_reads = Some((reads, Box::new(change)));
    }

    /// After the next send, read number `n` of the Home Screen (from 1) fails, once.
    pub fn fail_read_after_send(&self, n: usize) {
        self.script().fail_read_after_send = Some(n);
    }

    /// Forget every scripted change and read failure that has not run yet.
    pub fn forget_script(&self) {
        *self.script() = Script::default();
    }

    /// Read number `n` of the Home Screen from now on (from 1) fails, once.
    pub fn fail_read(&self, n: usize) {
        self.script().fail_in = Some(n);
    }

    /// The next send is lost: the phone keeps its state, and the runner learns only that the
    /// outcome is unknown.
    pub fn lose_next_send(&self) {
        self.script().lose_next_send = true;
    }

    /// The next send lands, then every read of the Home Screen fails until
    /// [`DemoPhone::speak_again`]: a phone unplugged right after a write.
    pub fn go_silent_after_send(&self) {
        self.script().silent_after_send = true;
    }

    /// The Home Screen answers reads again.
    pub fn speak_again(&self) {
        self.script().silent = false;
    }

    /// `setIconState` commands that reached the phone.
    #[must_use]
    pub fn sends(&self) -> usize {
        self.sim().sends()
    }

    /// The phone's state as the sim holds it: item ids by page, in order. Independent of core.
    #[must_use]
    pub fn page_ids(&self) -> Vec<Vec<String>> {
        self.sim().device().state().page_ids()
    }

    fn read<T>(
        &self,
        run: impl FnOnce(
            &mut SimSession<NoFaults>,
            tidy_sim::ConnId,
        ) -> Result<T, tidy_sim::SessionError>,
    ) -> Result<T, DeviceError> {
        let mut sim = self.sim();
        let conn = sim.connect().map_err(transport)?;
        let got = run(&mut sim, conn);
        sim.close(conn);
        got.map_err(transport)
    }
}

impl Default for DemoPhone {
    fn default() -> Self {
        Self::new()
    }
}

impl Device for DemoPhone {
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
        let fails = {
            let mut script = self.script();
            let planned = match script.fail_in.as_mut() {
                Some(1) => {
                    script.fail_in = None;
                    true
                }
                Some(n) => {
                    *n -= 1;
                    false
                }
                None => false,
            };
            script.silent || planned
        };
        if fails {
            self.looks.saw_other();
            return Err(DeviceError::Gone);
        }
        let got = self.read(SimSession::get_icon_state).and_then(|b| {
            RawReply::parse(Bytes::from(b)).map_err(|_| DeviceError::Protocol("not a plist"))
        });
        match &got {
            Ok(reply) => self.looks.saw(reply),
            Err(_) => self.looks.saw_other(),
        }
        if got.is_ok() {
            let change = {
                let mut script = self.script();
                match script.after_reads.as_mut() {
                    Some((1, _)) => script.after_reads.take().map(|(_, change)| change),
                    Some((n, _)) => {
                        *n -= 1;
                        None
                    }
                    None => None,
                }
            };
            if let Some(change) = change {
                change(self.sim().device_mut());
            }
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

impl WriteDevice for DemoPhone {
    async fn send_icon_state(
        &self,
        framed: &Bytes,
        _reply_wait: Duration,
    ) -> Result<Option<Bytes>, SendError> {
        let (lose, after) = {
            let mut script = self.script();
            script.silent = std::mem::take(&mut script.silent_after_send);
            script.fail_in = script.fail_read_after_send.take();
            if let Some(armed) = script.after_send_reads.take() {
                script.after_reads = Some(armed);
            }
            (
                std::mem::take(&mut script.lose_next_send),
                script.after_send.take(),
            )
        };
        let mut sim = self.sim();
        let conn = sim
            .connect()
            .map_err(|e| SendError::NotSent(transport(e)))?;
        self.looks.saw_other();
        let over = state_of(sim.device());
        let whole = sim.device().state().clone();
        let kept = lose.then(|| whole.clone());
        let sent = sim.set_icon_state(conn, framed);
        if let Some(state) = kept {
            *sim.device_mut().state_mut() = state;
        }
        let left = state_of(sim.device());
        let (parts, unwritten) = changed(&whole, sim.device().state());
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(SendRecord {
                over,
                left,
                changed: parts,
                unwritten,
            });
        if let Some(change) = after {
            change(sim.device_mut());
        }
        if let Err(e) = sent {
            return Err(SendError::Uncertain(transport(e)));
        }
        if lose {
            sim.close(conn);
            return Err(SendError::Uncertain(DeviceError::Gone));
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
