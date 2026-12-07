//! The subcommands. Each is a function over a [`Ctx`]; the ones that write take the Demo phone
//! only.

mod apply;
mod approve;
mod backups;
mod demo;
mod mcp;
mod plan;
mod read;
mod restore;

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tidy_core::{
    ApplyConfig, Device, HelperList, Inventory, PageUuid, Session, Udid, decode_inventory,
};
use tidy_device::IdeviceDevice;

use crate::args::Command;
use crate::env::{CliError, Disk, Paths, Terminal};
use crate::format::Names;
use crate::phone::SimPhone;

pub(crate) type Res<T> = Result<T, CliError>;

/// What a command works with.
pub(crate) struct Ctx<'a> {
    pub out: &'a mut dyn Write,
    pub term: &'a mut dyn Terminal,
    pub root: PathBuf,
    pub demo: bool,
    pub udid: Option<String>,
}

/// The phone a command reads. Only the Demo phone takes a write.
pub(crate) enum Target {
    Demo(Arc<SimPhone>),
    Phone(Arc<IdeviceDevice>),
}

/// Run `$body` with `$dev` bound to the phone of either kind.
macro_rules! on_phone {
    ($target:expr, $dev:ident => $body:expr) => {
        match $target {
            $crate::commands::Target::Demo($dev) => $body,
            $crate::commands::Target::Phone($dev) => $body,
        }
    };
}
pub(crate) use on_phone;

/// The shortest settle window the engine accepts: two reads over 6 seconds
/// (`SettlePolicy::MIN_WINDOW`).
pub(crate) fn demo_config() -> ApplyConfig {
    ApplyConfig {
        readbacks: 2,
        first_delay: Duration::from_secs(3),
        interval: Duration::from_secs(3),
        deadline: Duration::from_secs(5),
        force: false,
    }
}

/// The error of a write the person did not confirm. Exit code 1: the answer is no.
pub(crate) const CANCELLED: &str = "Cancelled. Nothing was written.";

/// The message every write command gives for a real phone.
pub(crate) const REAL_PHONE_WRITE: &str = "tidy cannot write to a real phone yet: this version \
only reads it. Nothing was sent. Use `tidy plan <file>` to preview a layout file on your phone, \
and `--demo` to try `apply` and `restore` on the simulated phone.";

/// The message `tidy mcp` gives for a real phone: it serves the Demo phone only for now.
pub(crate) const REAL_PHONE_MCP: &str = "`tidy mcp` serves only the Demo phone in this version: \
an MCP server for a real phone waits until tidy has done its first write and read-back on a real \
phone. Nothing was opened. Use `tidy mcp --demo`.";

/// The message `tidy approve` gives for a real phone: like `apply`, it cannot write to one yet.
pub(crate) const REAL_PHONE_APPROVE: &str = "tidy cannot write to a real phone yet: this version \
only reads it, so `tidy approve` has nothing it may decide on a real phone. Nothing was sent. \
Use `--demo` to try `tidy mcp` and `tidy approve` on the simulated phone.";

impl Ctx<'_> {
    pub fn paths(&self) -> Paths {
        Paths::of(&self.root, self.demo)
    }

    pub fn disk(&self) -> Res<Disk> {
        Disk::open(&self.paths())
    }

    /// The phone: the Demo phone, or the one real phone on USB.
    pub async fn open(&self) -> Res<Target> {
        if self.demo {
            let phone =
                SimPhone::open(&self.paths().phone).map_err(|e| CliError::failed(e.to_string()))?;
            return Ok(Target::Demo(Arc::new(phone)));
        }
        let udid = self
            .udid
            .as_deref()
            .map(Udid::parse)
            .transpose()
            .map_err(|_| CliError::failed("--udid is not a phone id"))?;
        let phone = IdeviceDevice::open(udid.as_ref()).await.map_err(|e| {
            CliError::failed(format!(
                "tidy could not open a phone over USB: {e}. Unlock it, trust this Mac, and \
                 plug it in; or use `--demo`."
            ))
        })?;
        Ok(Target::Phone(Arc::new(phone)))
    }
}

/// A phone's first read: the draft to edit, and the app list when it came.
pub(crate) struct Loaded {
    pub session: Session,
    pub inventory: Option<Inventory>,
}

pub(crate) async fn load<D: Device>(dev: &D) -> Res<Loaded> {
    let read = |what: &str, e: tidy_core::DeviceError| {
        CliError::failed(format!("tidy could not read the {what}: {e}"))
    };
    let grid = dev.read_grid().await.map_err(|e| read("phone's grid", e))?;
    let reply = dev
        .read_icon_state()
        .await
        .map_err(|e| read("Home Screen", e))?;
    let (session, _notes) = Session::read(&reply, Arc::new(grid), dev.looks()).map_err(|_| {
        CliError::failed("tidy could not understand the Home Screen the phone sent")
    })?;
    let inventory = match dev.read_inventory().await {
        Ok(raw) => decode_inventory(&raw, &HelperList::default()).ok(),
        Err(_) => None,
    };
    Ok(Loaded { session, inventory })
}

pub(crate) fn names(inventory: Option<&Inventory>) -> Names {
    inventory.map_or_else(HashMap::new, |inv| {
        inv.iter()
            .map(|a| (a.bundle.as_str().to_owned(), a.name.reveal().to_owned()))
            .collect()
    })
}

/// Page ids for new pages: random version 4 UUIDs, so no two writes reuse one. Should the OS
/// give no random bytes, a counter that never restarts in this process stands in.
pub(crate) fn page_ids() -> impl FnMut() -> PageUuid + Send {
    use std::fmt::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    || {
        let mut b = [0u8; 16];
        if getrandom::fill(&mut b).is_err() {
            b[..8].copy_from_slice(&NEXT.fetch_add(1, Ordering::Relaxed).to_be_bytes());
            b[8..].copy_from_slice(b"tidy-cli");
        }
        b[6] = (b[6] & 0x0F) | 0x40;
        b[8] = (b[8] & 0x3F) | 0x80;
        let hex = b.iter().fold(String::with_capacity(32), |mut out, x| {
            let _ = write!(out, "{x:02X}");
            out
        });
        PageUuid::parse(&format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        ))
        .expect("a valid UUID")
    }
}

/// A new apply id: unique per run, in the alphabet journals allow.
pub(crate) fn apply_id() -> tidy_engine::ApplyId {
    use std::fmt::Write as _;
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    let tail = b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    });
    tidy_engine::ApplyId::parse(&format!("apply-{ms}-{tail}")).expect("a valid apply id")
}

/// Ask the person to confirm a write by typing `<verb> <n>`, where `n` is the number of changes
/// shown. A terminal is required: a pipe or a script cannot approve a write.
pub(crate) fn confirm(ctx: &mut Ctx<'_>, verb: &str, n: usize, what: &str) -> Res<bool> {
    if !ctx.term.is_interactive() {
        return Err(CliError::failed(format!(
            "`tidy {verb}` needs a terminal: tidy asks you to confirm each write, and a pipe or \
             a script cannot. Nothing was sent."
        )));
    }
    let expect = format!("{verb} {n}");
    let answer = ctx.term.ask(&format!(
        "Type `{expect}` to {what}; anything else cancels: "
    ))?;
    Ok(answer.trim() == expect)
}

/// Run one command.
pub(crate) async fn run(ctx: &mut Ctx<'_>, command: &Command) -> Res<()> {
    match command {
        Command::Read { format } => read::run(ctx, *format).await,
        Command::Plan { file } => plan::run(ctx, file).await,
        Command::Apply { file, glitch } => apply::run(ctx, file, *glitch).await,
        Command::Mcp => mcp::run(ctx).await,
        Command::Approve { request } => approve::run(ctx, request.as_deref()).await,
        Command::Backups => backups::run(ctx).await,
        Command::Restore { apply } => restore::run(ctx, apply.as_deref()).await,
        Command::Demo(action) => demo::run(ctx, action),
    }
}
