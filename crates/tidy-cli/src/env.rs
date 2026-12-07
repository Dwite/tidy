//! What the CLI needs from its surroundings: output streams, a terminal to ask on, a clock, and
//! where its files live. A test passes its own; `main` passes the process's.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use tidy_engine::{FileStore, Stores};

use crate::format::clean_message;

/// How a command ends when it does not succeed.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// The command line is wrong. Exit code 2.
    #[error("{0}")]
    Usage(String),
    /// The command ran and the answer is no: a refusal, or a failure. Exit code 1.
    #[error("{0}")]
    Failed(String),
}

impl CliError {
    pub fn failed(text: impl Into<String>) -> Self {
        Self::Failed(clean_message(&text.into()))
    }

    /// The process exit code.
    pub fn code(&self) -> u8 {
        match self {
            Self::Usage(_) => 2,
            Self::Failed(_) => 1,
        }
    }
}

impl From<io::Error> for CliError {
    fn from(e: io::Error) -> Self {
        Self::failed(format!("input or output failed: {e}"))
    }
}

/// A person at a keyboard, or the lack of one.
pub trait Terminal {
    /// Whether a person can answer: stdin and stdout are a terminal. A write is approved only
    /// on one (O§9): a pipe or a script cannot approve it.
    fn is_interactive(&self) -> bool;

    /// Show `prompt` and read one line.
    fn ask(&mut self, prompt: &str) -> io::Result<String>;
}

/// The process's own terminal.
#[derive(Debug, Default)]
pub struct StdTerminal;

impl Terminal for StdTerminal {
    fn is_interactive(&self) -> bool {
        io::stdin().is_terminal() && io::stdout().is_terminal()
    }

    fn ask(&mut self, prompt: &str) -> io::Result<String> {
        let mut out = io::stdout().lock();
        write!(out, "{prompt}")?;
        out.flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok(line)
    }
}

/// How the engine's clock runs: it builds the tokio runtime a command runs on.
///
/// The CLI runs on real time ([`Pace::real`]): the settle window of a write takes the seconds
/// it says. A test passes a runtime on a paused clock (tokio's `start_paused`, from its
/// `test-util` feature), so the window takes no real time and every read and send keeps its
/// order. Only a test enables that feature: the binary never builds such a runtime.
pub struct Pace(Box<dyn FnOnce() -> io::Result<tokio::runtime::Runtime>>);

impl Pace {
    /// Real time, and the IO driver: a real phone is a socket (usbmuxd).
    #[must_use]
    pub fn real() -> Self {
        Self::with(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_io()
                .enable_time()
                .build()
        })
    }

    /// The runtime `build` returns. It must run timers on the current thread.
    #[must_use]
    pub fn with(build: impl FnOnce() -> io::Result<tokio::runtime::Runtime> + 'static) -> Self {
        Self(Box::new(build))
    }

    pub(crate) fn runtime(self) -> io::Result<tokio::runtime::Runtime> {
        (self.0)()
    }
}

/// Everything outside the process that a run touches.
pub struct Env<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    pub terminal: &'a mut dyn Terminal,
    pub pace: Pace,
    /// Where tidy keeps its files when the command line does not say (`--root`). `None`: the
    /// command line must say.
    pub default_root: Option<PathBuf>,
}

/// Where the files of one phone's kind live under the root.
pub struct Paths {
    /// The Demo phone's history (Demo only).
    pub phone: PathBuf,
    /// Locks, journals and pin books: a [`FileStore`].
    pub store: PathBuf,
    /// Backups of the phone's Home Screen.
    pub backups: PathBuf,
    /// Everything of the Demo phone (Demo only): `tidy demo reset` removes it.
    pub base: PathBuf,
}

impl Paths {
    /// The Demo keeps everything under `<root>/demo`, apart from real phones' files.
    pub fn of(root: &Path, demo: bool) -> Self {
        let base = if demo {
            root.join("demo")
        } else {
            root.to_owned()
        };
        Self {
            phone: base.join("phone"),
            store: base.join("store"),
            backups: base.join("backups"),
            base,
        }
    }
}

/// The backups of this machine: private files on macOS and the other Unix systems. Elsewhere
/// tidy keeps none: the store is not built (tidy ships on macOS), and every call says so.
#[cfg(unix)]
pub type BackupDir = tidy_device::BackupStore;

#[cfg(not(unix))]
#[derive(Debug)]
pub struct BackupDir;

#[cfg(not(unix))]
#[derive(Debug, thiserror::Error)]
#[error("tidy keeps backups on macOS only")]
pub struct NoBackupFiles;

#[cfg(not(unix))]
impl tidy_core::Backups for BackupDir {
    type Error = NoBackupFiles;

    fn save(
        &self,
        _: &tidy_core::Udid,
        _: &tidy_core::RawReply,
        _: std::time::SystemTime,
    ) -> Result<tidy_core::BackupId, NoBackupFiles> {
        Err(NoBackupFiles)
    }

    fn load(
        &self,
        _: &tidy_core::Udid,
        _: &tidy_core::BackupId,
    ) -> Result<tidy_core::RawReply, NoBackupFiles> {
        Err(NoBackupFiles)
    }
}

/// The files a write, a recovery or a Restore uses.
pub struct Disk {
    pub store: FileStore,
    pub backups: BackupDir,
}

impl Disk {
    pub fn open(paths: &Paths) -> Result<Self, CliError> {
        let store = FileStore::new(&paths.store)
            .map_err(|e| CliError::failed(format!("tidy cannot use its store: {e}")))?;
        #[cfg(unix)]
        let backups = tidy_device::BackupStore::new(&paths.backups);
        #[cfg(not(unix))]
        let backups = BackupDir;
        Ok(Self { store, backups })
    }

    pub fn stores(&self) -> Stores<'_, BackupDir> {
        Stores::new(&self.backups, &self.store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real phone is a socket: the real runtime must drive one, or every real-phone command
    /// panics with "IO is disabled".
    #[cfg(unix)]
    #[test]
    fn the_real_runtime_drives_sockets() {
        let rt = Pace::real().runtime().expect("a runtime");
        rt.block_on(async {
            let (a, _b) = tokio::net::UnixStream::pair().expect("a socket pair");
            a.writable().await.expect("a writable socket");
        });
    }
}
