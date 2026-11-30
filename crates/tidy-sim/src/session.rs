//! `SimSession`: connections, a virtual step counter, fault injection and a wire log around a `SimDevice`.
//!
//! No real time. One step is one command or one `wait_reply` step. The session is sync; the async
//! `Device` adapter comes with the engine PR.
//!
//! Faults are a type parameter. `SimSession<NoFaults>` (the Demo, G15) has no fault by type. A
//! `SimSession<Faults>` runs a test's fault script; `Faults` exists only with the `faults` cargo feature,
//! which only dev-dependencies turn on.

use std::collections::{BTreeMap, VecDeque};

use crate::apply::SetResult;
use crate::device::{LookupOptions, SimDevice};
use crate::model::App;
use crate::quirks::ReplyMode;

/// Udid the phone claims after a `swap_udid_on_reopen` fault. It matches the fake pattern (P40).
pub const SWAPPED_UDID: &str = "00000001-0000000000000000";

/// A connection to a service. Each is closed by the client, or by a dropped tunnel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConnId(pub u32);

/// Index of a crash point in the session, from 0. Every command is one, `wait_reply` included; `close` is
/// not, because a restart drops every connection anyway. `crash_after: Some(WireStep(n))` crashes the
/// client right after crash point `n` took effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireStep(pub u32);

/// Where a session's faults come from. Sealed: `NoFaults` and, with the `faults` feature, `Faults`.
pub trait FaultScript: sealed::Sealed + std::fmt::Debug {
    /// C7: an app to install as the next send arrives.
    fn take_install(&mut self) -> Option<String> {
        None
    }
    /// P23: whether this send drops the tunnel.
    fn take_tunnel_drop(&mut self) -> bool {
        false
    }
    /// P28: whether this reopen reports another phone.
    fn take_udid_swap(&mut self) -> bool {
        false
    }
    /// Whether this read fails.
    fn take_read_failure(&mut self) -> bool {
        false
    }
    /// Whether the client dies right after crash point `step`.
    fn take_crash(&mut self, _step: WireStep) -> bool {
        false
    }
    /// A restarted client has no crash script.
    fn forget_crash(&mut self) {}
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::NoFaults {}
    #[cfg(feature = "faults")]
    impl Sealed for super::Faults {}
}

/// No faults, by type: the Demo (G15).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoFaults;

impl FaultScript for NoFaults {}

/// Scripted faults. Each fault fires once, except `fail_reads`, which counts down. Test support only.
#[cfg(feature = "faults")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Faults {
    /// P23: the next send applies, then the tunnel dies. Every later command fails until `reopen`.
    pub drop_tunnel_on_send: bool,
    /// P28: the next `reopen` reports another phone's UDID.
    pub swap_udid_on_reopen: bool,
    /// The next N reads (`getIconState`, `Lookup`, metrics) fail.
    pub fail_reads: u8,
    /// C7: this app is installed on the phone at the moment the next send arrives, after the client
    /// computed `ignored`.
    pub install_app_during_write: Option<String>,
    /// The client process dies right after this step took effect.
    pub crash_after: Option<WireStep>,
}

#[cfg(feature = "faults")]
impl Faults {
    pub fn none() -> Self {
        Self::default()
    }
}

#[cfg(feature = "faults")]
impl FaultScript for Faults {
    fn take_install(&mut self) -> Option<String> {
        self.install_app_during_write.take()
    }

    fn take_tunnel_drop(&mut self) -> bool {
        std::mem::take(&mut self.drop_tunnel_on_send)
    }

    fn take_udid_swap(&mut self) -> bool {
        std::mem::take(&mut self.swap_udid_on_reopen)
    }

    fn take_read_failure(&mut self) -> bool {
        if self.fail_reads == 0 {
            return false;
        }
        self.fail_reads -= 1;
        true
    }

    fn take_crash(&mut self, step: WireStep) -> bool {
        if self.crash_after != Some(step) {
            return false;
        }
        self.crash_after = None;
        true
    }

    fn forget_crash(&mut self) {
        self.crash_after = None;
    }
}

/// What the sim saw on the wire. Tests assert on this, for example "no `SetIconState` was sent".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireEvent {
    Connect {
        conn: ConnId,
    },
    Close {
        conn: ConnId,
    },
    Identify,
    GetIconState {
        conn: ConnId,
    },
    Lookup {
        conn: ConnId,
        show_placeholders: bool,
    },
    Metrics {
        conn: ConnId,
    },
    SetIconState {
        conn: ConnId,
        len: usize,
        applied: bool,
    },
    /// The client waited `steps` virtual steps for a reply and got `got` bytes.
    WaitReply {
        conn: ConnId,
        steps: u32,
        got: usize,
    },
    /// P22: a command ran on a connection that had already sent `setIconState`.
    ReusedAfterSend {
        conn: ConnId,
    },
    Reopen {
        udid: String,
    },
    Fault(FaultKind),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FaultKind {
    TunnelDropped,
    UdidSwapped,
    ReadFailed,
    AppInstalled(String),
    Crashed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionError {
    /// The client process crashed (`crash_after`). Call `restart` to bring up a new client.
    Crashed,
    /// This send applied, then the tunnel dropped (P23).
    TunnelDropped,
    /// The tunnel is down. Call `reopen`.
    TunnelDown,
    /// A scripted read failure.
    ReadFailed,
    /// The connection does not exist or was closed.
    ConnClosed,
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Crashed => "client crashed",
            Self::TunnelDropped => "tunnel dropped by the send",
            Self::TunnelDown => "tunnel is down",
            Self::ReadFailed => "scripted read failure",
            Self::ConnClosed => "connection closed",
        })
    }
}

impl std::error::Error for SessionError {}

#[derive(Debug, Default)]
struct Conn {
    /// A `setIconState` went out on this connection.
    sent: bool,
    /// Replies to sends on this connection still in the socket, oldest first, each with the step it is
    /// due at. The client reads them in that order.
    replies: VecDeque<u64>,
}

/// The fake phone as a client sees it.
#[derive(Debug)]
pub struct SimSession<F = NoFaults> {
    dev: SimDevice,
    faults: F,
    events: Vec<WireEvent>,
    conns: BTreeMap<ConnId, Conn>,
    next_conn: u32,
    tunnel_up: bool,
    crashed: bool,
    step: u64,
    ops: u32,
    claimed_udid: Option<String>,
}

impl SimSession<NoFaults> {
    /// A session that cannot have faults: the Demo shape (G15).
    pub fn clean(dev: SimDevice) -> Self {
        Self::with_faults(dev, NoFaults)
    }
}

#[cfg(feature = "faults")]
impl SimSession<Faults> {
    pub fn new(dev: SimDevice, faults: Faults) -> Self {
        Self::with_faults(dev, faults)
    }

    pub fn faults_mut(&mut self) -> &mut Faults {
        &mut self.faults
    }
}

impl<F: FaultScript> SimSession<F> {
    fn with_faults(dev: SimDevice, faults: F) -> Self {
        Self {
            dev,
            faults,
            events: Vec::new(),
            conns: BTreeMap::new(),
            next_conn: 1,
            tunnel_up: true,
            crashed: false,
            step: 0,
            ops: 0,
            claimed_udid: None,
        }
    }

    pub fn device(&self) -> &SimDevice {
        &self.dev
    }

    pub fn device_mut(&mut self) -> &mut SimDevice {
        &mut self.dev
    }

    pub fn into_device(self) -> SimDevice {
        self.dev
    }

    pub fn events(&self) -> &[WireEvent] {
        &self.events
    }

    /// The virtual clock: one tick per command, plus the steps a client waits for a reply.
    pub fn step(&self) -> u64 {
        self.step
    }

    /// How many `setIconState` commands reached the phone.
    pub fn sends(&self) -> usize {
        self.events
            .iter()
            .filter(|e| matches!(e, WireEvent::SetIconState { .. }))
            .count()
    }

    pub fn reused_after_send(&self) -> bool {
        self.events
            .iter()
            .any(|e| matches!(e, WireEvent::ReusedAfterSend { .. }))
    }

    /// A new client process after a crash. The phone and the log stay; connections and the crash script
    /// are gone.
    pub fn restart(&mut self) {
        self.crashed = false;
        self.conns.clear();
        self.faults.forget_crash();
        self.tunnel_up = true;
    }

    // ---- commands ---------------------------------------------------------------------------

    /// The phone's UDID as the lockdown handshake reports it.
    pub fn identify(&mut self) -> Result<String, SessionError> {
        self.alive()?;
        let udid = self.udid();
        self.finish(WireEvent::Identify)?;
        Ok(udid)
    }

    /// Open a connection (one service session).
    pub fn connect(&mut self) -> Result<ConnId, SessionError> {
        self.alive()?;
        let conn = ConnId(self.next_conn);
        self.next_conn += 1;
        self.conns.insert(conn, Conn::default());
        self.finish(WireEvent::Connect { conn })?;
        Ok(conn)
    }

    pub fn close(&mut self, conn: ConnId) {
        if self.conns.remove(&conn).is_some() {
            self.events.push(WireEvent::Close { conn });
        }
    }

    pub fn get_icon_state(&mut self, conn: ConnId) -> Result<Vec<u8>, SessionError> {
        self.begin(conn)?;
        let event = WireEvent::GetIconState { conn };
        if self.read_fails() {
            self.finish(event)?;
            return Err(SessionError::ReadFailed);
        }
        let bytes = self.dev.get_icon_state();
        let bytes = self.stale_reply(conn).unwrap_or(bytes);
        self.finish(event)?;
        Ok(bytes)
    }

    pub fn lookup(&mut self, conn: ConnId, opts: &LookupOptions) -> Result<Vec<u8>, SessionError> {
        self.begin(conn)?;
        let event = WireEvent::Lookup {
            conn,
            show_placeholders: opts.show_placeholders,
        };
        if self.read_fails() {
            self.finish(event)?;
            return Err(SessionError::ReadFailed);
        }
        let bytes = self.dev.lookup(opts);
        let bytes = self.stale_reply(conn).unwrap_or(bytes);
        self.finish(event)?;
        Ok(bytes)
    }

    pub fn metrics(&mut self, conn: ConnId) -> Result<Vec<u8>, SessionError> {
        self.begin(conn)?;
        let event = WireEvent::Metrics { conn };
        if self.read_fails() {
            self.finish(event)?;
            return Err(SessionError::ReadFailed);
        }
        let bytes = self.dev.metrics();
        let bytes = self.stale_reply(conn).unwrap_or(bytes);
        self.finish(event)?;
        Ok(bytes)
    }

    /// Send `setIconState`. The client must not reuse `conn` afterwards (P22).
    pub fn set_icon_state(
        &mut self,
        conn: ConnId,
        payload: &[u8],
    ) -> Result<SetResult, SessionError> {
        self.begin(conn)?;
        if let Some(bundle) = self.faults.take_install() {
            self.dev.state_mut().install(App::user(&bundle, &bundle));
            self.events
                .push(WireEvent::Fault(FaultKind::AppInstalled(bundle)));
        }
        let result = self.dev.set_icon_state(payload);
        let applied = matches!(result.outcome, crate::apply::SetOutcome::Applied(_));
        if let Some(c) = self.conns.get_mut(&conn) {
            c.sent = true;
            match result.reply {
                ReplyMode::None => {}
                ReplyMode::FourBytes => c.replies.push_back(self.step),
                ReplyMode::Late(n) => c.replies.push_back(self.step + u64::from(n)),
            }
        }
        let drop = self.faults.take_tunnel_drop();
        if drop {
            self.tunnel_up = false;
            self.conns.clear();
            self.events.push(WireEvent::Fault(FaultKind::TunnelDropped));
        }
        self.finish(WireEvent::SetIconState {
            conn,
            len: payload.len(),
            applied,
        })?;
        if drop {
            return Err(SessionError::TunnelDropped);
        }
        Ok(result)
    }

    /// Wait up to `steps` virtual steps for the reply to a send. `None` means silence: the outcome is
    /// unknown and only a fresh-connection read can tell (P21). A crash point: it can consume the reply.
    pub fn wait_reply(
        &mut self,
        conn: ConnId,
        steps: u32,
    ) -> Result<Option<Vec<u8>>, SessionError> {
        self.alive()?;
        let c = self.conns.get_mut(&conn).ok_or(SessionError::ConnClosed)?;
        let got = take_due(&mut c.replies, self.step + u64::from(steps));
        let event = WireEvent::WaitReply {
            conn,
            steps,
            got: got.as_ref().map_or(0, Vec::len),
        };
        self.record(event, u64::from(steps))?;
        Ok(got)
    }

    /// Bring the tunnel back up and report the phone's UDID.
    pub fn reopen(&mut self) -> Result<String, SessionError> {
        if self.crashed {
            return Err(SessionError::Crashed);
        }
        self.tunnel_up = true;
        self.claimed_udid = if self.faults.take_udid_swap() {
            self.events.push(WireEvent::Fault(FaultKind::UdidSwapped));
            Some(SWAPPED_UDID.to_owned())
        } else {
            None
        };
        let udid = self.udid();
        self.finish(WireEvent::Reopen { udid: udid.clone() })?;
        Ok(udid)
    }

    // ---- internals --------------------------------------------------------------------------

    fn udid(&self) -> String {
        self.claimed_udid
            .clone()
            .unwrap_or_else(|| self.dev.udid().to_owned())
    }

    fn alive(&self) -> Result<(), SessionError> {
        if self.crashed {
            Err(SessionError::Crashed)
        } else if !self.tunnel_up {
            Err(SessionError::TunnelDown)
        } else {
            Ok(())
        }
    }

    /// Start a command on `conn`. P22: a command on a connection that already sent is logged as reuse,
    /// a second send included.
    fn begin(&mut self, conn: ConnId) -> Result<(), SessionError> {
        self.alive()?;
        let c = self.conns.get(&conn).ok_or(SessionError::ConnClosed)?;
        if c.sent {
            self.events.push(WireEvent::ReusedAfterSend { conn });
        }
        Ok(())
    }

    fn read_fails(&mut self) -> bool {
        if !self.faults.take_read_failure() {
            return false;
        }
        self.events.push(WireEvent::Fault(FaultKind::ReadFailed));
        true
    }

    /// P22: if the reply to an earlier send is in the socket by the time this command's answer is read
    /// (the end of its step), the client reads those four bytes instead, and the real answer is lost. A
    /// reply that is not due yet stays in the socket.
    fn stale_reply(&mut self, conn: ConnId) -> Option<Vec<u8>> {
        let done = self.step + 1;
        take_due(&mut self.conns.get_mut(&conn)?.replies, done)
    }

    /// A finished command: one step.
    fn finish(&mut self, event: WireEvent) -> Result<(), SessionError> {
        self.record(event, 1)
    }

    /// Log a finished crash point, move the clock and fire `crash_after`.
    fn record(&mut self, event: WireEvent, steps: u64) -> Result<(), SessionError> {
        self.step += steps;
        self.events.push(event);
        let index = self.ops;
        self.ops += 1;
        if self.faults.take_crash(WireStep(index)) {
            self.crashed = true;
            self.events.push(WireEvent::Fault(FaultKind::Crashed));
            return Err(SessionError::Crashed);
        }
        Ok(())
    }
}

/// The oldest reply in the socket, if it is due by step `by`. A later reply waits behind it.
fn take_due(replies: &mut VecDeque<u64>, by: u64) -> Option<Vec<u8>> {
    replies.front().is_some_and(|&due| due <= by).then(|| {
        replies.pop_front();
        vec![0; 4]
    })
}
